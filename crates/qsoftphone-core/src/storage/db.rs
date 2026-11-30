//! The SQLite handle and its schema.
//!
//! `rusqlite` is built with the `bundled` feature, so SQLite is
//! compiled into the binary — no system SQLite and no runtime DLL to
//! ship. The schema mirrors the C++ app's tables
//! (`src/core/history/CallHistory.cpp`).

use std::path::Path;
use std::sync::Mutex;

use rusqlite::Connection;

use crate::error::{Error, Result};

/// A SQLite database with the app's schema applied.
#[derive(Debug)]
pub struct Db {
    conn: Mutex<Connection>,
}

impl Db {
    /// Open (creating if needed) a database file and apply the schema.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        Self::from_connection(Connection::open(path)?)
    }

    /// An in-memory database. Used by the tests.
    pub fn open_in_memory() -> Result<Self> {
        Self::from_connection(Connection::open_in_memory()?)
    }

    fn from_connection(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA journal_mode = WAL;",
        )?;
        let db = Db {
            conn: Mutex::new(conn),
        };
        db.migrate()?;
        Ok(db)
    }

    /// Run the schema.
    ///
    /// `CREATE TABLE IF NOT EXISTS` throughout, so opening an existing
    /// database is a no-op and the schema can grow over time.
    fn migrate(&self) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute_batch(
                r#"
                CREATE TABLE IF NOT EXISTS accounts (
                    id                   TEXT    PRIMARY KEY,
                    label                TEXT    NOT NULL DEFAULT '',
                    registrar            TEXT    NOT NULL DEFAULT '',
                    user                 TEXT    NOT NULL DEFAULT '',
                    password             TEXT    NOT NULL DEFAULT '',
                    transport            TEXT    NOT NULL DEFAULT 'udp',
                    domain               TEXT    NOT NULL DEFAULT '',
                    outbound_proxy       TEXT    NOT NULL DEFAULT '',
                    caller_id_header     TEXT    NOT NULL DEFAULT '',
                    dialed_number_header TEXT    NOT NULL DEFAULT '',
                    capture_headers      TEXT    NOT NULL DEFAULT '[]',
                    custom_headers       TEXT    NOT NULL DEFAULT '[]',
                    blf_extensions       TEXT    NOT NULL DEFAULT '[]',
                    blf_pickup_prefix   TEXT    NOT NULL DEFAULT '',
                    crm_preset_id        TEXT    NOT NULL DEFAULT '',
                    ringtone_file        TEXT    NOT NULL DEFAULT '',
                    status               TEXT    NOT NULL DEFAULT 'ready',
                    status_action        TEXT    NOT NULL DEFAULT '',
                    created_at           INTEGER NOT NULL DEFAULT 0,
                    updated_at           INTEGER NOT NULL DEFAULT 0,
                    -- The forwarding rule of the account. The two
                    -- columns are at the end of the table, because
                    -- that is where an older database gets them when
                    -- it is brought up to this schema.
                    forward_to           TEXT    NOT NULL DEFAULT '',
                    forward_delay_sec    INTEGER NOT NULL DEFAULT 0
                );

                CREATE TABLE IF NOT EXISTS contacts (
                    id           INTEGER PRIMARY KEY AUTOINCREMENT,
                    phone        TEXT    NOT NULL,
                    display_name TEXT    NOT NULL DEFAULT '',
                    organization TEXT    NOT NULL DEFAULT '',
                    job_title    TEXT    NOT NULL DEFAULT '',
                    email        TEXT    NOT NULL DEFAULT ''
                );
                CREATE INDEX IF NOT EXISTS idx_contacts_phone
                    ON contacts(phone);

                CREATE TABLE IF NOT EXISTS calls (
                    id            INTEGER PRIMARY KEY AUTOINCREMENT,
                    account_id    TEXT,
                    call_id       TEXT,
                    direction     TEXT,
                    remote_number TEXT,
                    remote_uri    TEXT,
                    remote_name   TEXT,
                    dialed_number TEXT,
                    started_at    INTEGER,
                    ended_at      INTEGER,
                    duration_sec  INTEGER,
                    sip_code      INTEGER,
                    hangup_cause  TEXT,
                    answered      INTEGER,
                    recorded      INTEGER,
                    -- Where the call went, when it was forwarded. Empty
                    -- = it was not forwarded. At the end of the table,
                    -- like every column that was added later.
                    forwarded_to  TEXT
                );
                CREATE INDEX IF NOT EXISTS idx_calls_started_at
                    ON calls(started_at);
                CREATE INDEX IF NOT EXISTS idx_calls_call_id
                    ON calls(call_id);

                CREATE TABLE IF NOT EXISTS messages (
                    id         INTEGER PRIMARY KEY AUTOINCREMENT,
                    account_id TEXT    NOT NULL DEFAULT '',
                    peer       TEXT    NOT NULL DEFAULT '',
                    peer_name  TEXT    NOT NULL DEFAULT '',
                    direction  TEXT    NOT NULL DEFAULT 'incoming',
                    body       TEXT    NOT NULL DEFAULT '',
                    sent_at    INTEGER NOT NULL DEFAULT 0,
                    read       INTEGER NOT NULL DEFAULT 0
                );
                CREATE INDEX IF NOT EXISTS idx_messages_peer
                    ON messages(peer);
                CREATE INDEX IF NOT EXISTS idx_messages_sent_at
                    ON messages(sent_at);
                "#,
            )?;
            Ok(())
        })?;

        self.add_missing_columns()?;
        Ok(())
    }

    /// Bring an older database up to the current schema.
    ///
    /// `CREATE TABLE IF NOT EXISTS` does not touch a table that
    /// already exists, so columns added after the first release need
    /// an explicit `ALTER TABLE`.
    fn add_missing_columns(&self) -> Result<()> {
        let additions = [
            ("calls", "dialed_number", "TEXT"),
            // The per-account ringtone: a column added after the first
            // release, so an older database has to be brought up to it.
            // The default matters: the rows that are already there get
            // an empty ringtone, not a null one.
            ("accounts", "ringtone_file", "TEXT NOT NULL DEFAULT ''"),
            // The extra headers an account puts on its outgoing calls.
            // A list of name/value pairs, stored as JSON — the same way
            // the capture allowlist is.
            ("accounts", "custom_headers", "TEXT NOT NULL DEFAULT '[]'"),
            // The extensions whose Busy Lamp Field an account watches.
            // A list of extension numbers, stored as JSON.
            ("accounts", "blf_extensions", "TEXT NOT NULL DEFAULT '[]'"),
            // The status the account shows — the **id** of a status.
            // The statuses themselves are the user's and live in the
            // settings file, so the column holds a word and not a
            // list. An account that is already in the table gets
            // "ready": that is the state a phone is in when nobody has
            // said otherwise.
            ("accounts", "status", "TEXT NOT NULL DEFAULT 'ready'"),
            // What happens when the status is set: a code to dial, a
            // script to run, an HTTP query to make or a plugin to hand
            // it to. Stored as JSON, like the headers above. Empty means
            // "nothing happens".
            //
            // The column is **not read any more**: the hook belongs to
            // the status and to the status alone. It is left where it
            // is so that a database that has it and one that does not
            // are the same database.
            ("accounts", "status_action", "TEXT NOT NULL DEFAULT ''"),
            // The prefix that picks up a call that is ringing on a
            // watched extension. Empty means the pickup is off: an
            // account that is already in the table keeps the lamps it
            // has and does not start picking up other people's calls.
            ("accounts", "blf_pickup_prefix", "TEXT NOT NULL DEFAULT ''"),
            // The forwarding rule of the account: the number its calls
            // go to, and how long they ring there first. Empty and
            // zero on an account that is already in the table — it
            // forwards nothing, exactly as it did before the rule
            // existed.
            ("accounts", "forward_to", "TEXT NOT NULL DEFAULT ''"),
            (
                "accounts",
                "forward_delay_sec",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            // Where a forwarded call went. Empty on a row that was
            // written before the forwarding existed — such a call was
            // not forwarded, and saying so is the truth.
            ("calls", "forwarded_to", "TEXT"),
        ];
        self.with_conn(|conn| {
            for (table, column, ty) in additions {
                if !column_exists(conn, table, column)? {
                    conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {ty}"), [])?;
                    tracing::info!(table, column, "added a missing column");
                }
            }
            Ok(())
        })
    }

    /// Run a closure with the connection.
    ///
    /// The connection is behind a mutex so that the stores can be
    /// shared across the UI thread and the SIP runtime without
    /// `rusqlite`'s `Connection` being `Sync`.
    pub fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| Error::Message("database mutex poisoned".into()))?;
        f(&conn)
    }
}

/// Does `table` already have a column called `column`?
fn column_exists(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if name.eq_ignore_ascii_case(column) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_in_memory_applies_the_schema() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn(|conn| {
            let tables: Vec<String> = conn
                .prepare(
                    "SELECT name FROM sqlite_master
                     WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
                     ORDER BY name",
                )?
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(tables, vec!["accounts", "calls", "contacts", "messages"]);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn an_older_database_gains_the_missing_column() {
        // A database created before `dialed_number` existed must be
        // brought up to the current schema on open.
        let dir = std::env::temp_dir().join(format!("qsoftphone-mig-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("history.sqlite");

        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE calls (
                    id            INTEGER PRIMARY KEY AUTOINCREMENT,
                    account_id    INTEGER,
                    call_id       TEXT,
                    direction     TEXT,
                    remote_number TEXT,
                    remote_uri    TEXT,
                    remote_name   TEXT,
                    started_at    INTEGER,
                    ended_at      INTEGER,
                    duration_sec  INTEGER,
                    sip_code      INTEGER,
                    hangup_cause  TEXT,
                    answered      INTEGER,
                    recorded      INTEGER
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO calls (call_id, remote_number) VALUES (?1, ?2)",
                rusqlite::params!["old-call", "6666"],
            )
            .unwrap();
        }

        let db = Db::open(&path).unwrap();
        let (has_column, old_row): (bool, i64) = db
            .with_conn(|conn| {
                let mut stmt = conn.prepare("PRAGMA table_info(calls)")?;
                let mut has = false;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let name: String = row.get(1)?;
                    if name == "dialed_number" {
                        has = true;
                    }
                }
                let n: i64 = conn.query_row("SELECT COUNT(*) FROM calls", [], |r| r.get(0))?;
                Ok((has, n))
            })
            .unwrap();

        assert!(has_column, "dialed_number should have been added");
        assert_eq!(old_row, 1, "existing rows must survive the migration");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_older_accounts_table_gains_the_ringtone_column() {
        // The per-account ringtone is a column added after the first
        // release: an older database has to be brought up to it, and
        // the accounts that are already in it have to survive.
        let dir = std::env::temp_dir().join(format!("qsoftphone-mig-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("accounts.sqlite");

        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE accounts (
                    id                   TEXT    PRIMARY KEY,
                    label                TEXT    NOT NULL DEFAULT '',
                    registrar            TEXT    NOT NULL DEFAULT '',
                    user                 TEXT    NOT NULL DEFAULT '',
                    password             TEXT    NOT NULL DEFAULT '',
                    transport            TEXT    NOT NULL DEFAULT 'udp',
                    domain               TEXT    NOT NULL DEFAULT '',
                    outbound_proxy       TEXT    NOT NULL DEFAULT '',
                    caller_id_header     TEXT    NOT NULL DEFAULT '',
                    dialed_number_header TEXT    NOT NULL DEFAULT '',
                    capture_headers      TEXT    NOT NULL DEFAULT '[]',
                    crm_preset_id        TEXT    NOT NULL DEFAULT '',
                    created_at           INTEGER NOT NULL DEFAULT 0,
                    updated_at           INTEGER NOT NULL DEFAULT 0
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO accounts (id, label, user) VALUES (?1, ?2, ?3)",
                rusqlite::params!["old-account", "Office", "104"],
            )
            .unwrap();
        }

        let db = Db::open(&path).unwrap();
        let (has_column, label, ringtone): (bool, String, String) = db
            .with_conn(|conn| {
                let mut stmt = conn.prepare("PRAGMA table_info(accounts)")?;
                let mut has = false;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let name: String = row.get(1)?;
                    if name == "ringtone_file" {
                        has = true;
                    }
                }
                let mut stmt = conn.prepare("SELECT label, ringtone_file FROM accounts")?;
                let mut rows = stmt.query([])?;
                let row = rows.next()?.expect("the old account is still there");
                Ok((has, row.get(0)?, row.get(1)?))
            })
            .unwrap();

        assert!(has_column, "ringtone_file should have been added");
        assert_eq!(label, "Office", "the old account must survive");
        assert_eq!(ringtone, "", "the new column starts empty");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_older_accounts_table_gains_the_custom_headers_column() {
        // The extra headers an account puts on its calls are a column
        // added after the first release: an older database has to be
        // brought up to it, and the account that is already in it has to
        // survive with no headers rather than with none at all.
        let dir = std::env::temp_dir().join(format!("qsoftphone-mig-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("accounts.sqlite");

        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE accounts (
                    id                   TEXT    PRIMARY KEY,
                    label                TEXT    NOT NULL DEFAULT '',
                    registrar            TEXT    NOT NULL DEFAULT '',
                    user                 TEXT    NOT NULL DEFAULT '',
                    password             TEXT    NOT NULL DEFAULT '',
                    transport            TEXT    NOT NULL DEFAULT 'udp',
                    domain               TEXT    NOT NULL DEFAULT '',
                    outbound_proxy       TEXT    NOT NULL DEFAULT '',
                    caller_id_header     TEXT    NOT NULL DEFAULT '',
                    dialed_number_header TEXT    NOT NULL DEFAULT '',
                    capture_headers      TEXT    NOT NULL DEFAULT '[]',
                    crm_preset_id        TEXT    NOT NULL DEFAULT '',
                    created_at           INTEGER NOT NULL DEFAULT 0,
                    updated_at           INTEGER NOT NULL DEFAULT 0
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO accounts (id, label, user) VALUES (?1, ?2, ?3)",
                rusqlite::params!["old-account", "Office", "104"],
            )
            .unwrap();
        }

        let db = Db::open(&path).unwrap();
        let headers: String = db
            .with_conn(|conn| {
                let mut stmt = conn.prepare("SELECT custom_headers FROM accounts")?;
                let mut rows = stmt.query([])?;
                let row = rows.next()?.expect("the old account is still there");
                Ok(row.get(0)?)
            })
            .unwrap();

        assert_eq!(
            headers, "[]",
            "the new column starts empty, so the account has no headers"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_older_database_gains_the_forwarding_columns() {
        // The forwarding rule and the column that says where a
        // forwarded call went are both columns added after the first
        // release: an older database has to be brought up to them, and
        // the rows that are already in it have to survive.
        let dir = std::env::temp_dir().join(format!("qsoftphone-mig-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("forward.sqlite");

        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE accounts (
                    id                   TEXT    PRIMARY KEY,
                    label                TEXT    NOT NULL DEFAULT '',
                    registrar            TEXT    NOT NULL DEFAULT '',
                    user                 TEXT    NOT NULL DEFAULT '',
                    password             TEXT    NOT NULL DEFAULT '',
                    transport            TEXT    NOT NULL DEFAULT 'udp',
                    domain               TEXT    NOT NULL DEFAULT '',
                    outbound_proxy       TEXT    NOT NULL DEFAULT '',
                    caller_id_header     TEXT    NOT NULL DEFAULT '',
                    dialed_number_header TEXT    NOT NULL DEFAULT '',
                    capture_headers      TEXT    NOT NULL DEFAULT '[]',
                    crm_preset_id        TEXT    NOT NULL DEFAULT '',
                    created_at           INTEGER NOT NULL DEFAULT 0,
                    updated_at           INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE calls (
                    id            INTEGER PRIMARY KEY AUTOINCREMENT,
                    account_id    TEXT,
                    call_id       TEXT,
                    direction     TEXT,
                    remote_number TEXT,
                    remote_uri    TEXT,
                    remote_name   TEXT,
                    dialed_number TEXT,
                    started_at    INTEGER,
                    ended_at      INTEGER,
                    duration_sec  INTEGER,
                    sip_code      INTEGER,
                    hangup_cause  TEXT,
                    answered      INTEGER,
                    recorded      INTEGER
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO accounts (id, label, user) VALUES (?1, ?2, ?3)",
                rusqlite::params!["old-account", "Office", "104"],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO calls (call_id, remote_number) VALUES (?1, ?2)",
                rusqlite::params!["old-call", "6666"],
            )
            .unwrap();
        }

        let db = Db::open(&path).unwrap();
        let (forward_to, delay, forwarded_to, accounts, calls): (
            String,
            i64,
            Option<String>,
            i64,
            i64,
        ) = db
            .with_conn(|conn| {
                let forward_to: String = conn.query_row(
                    "SELECT forward_to FROM accounts WHERE id = ?1",
                    rusqlite::params!["old-account"],
                    |r| r.get(0),
                )?;
                let delay: i64 = conn.query_row(
                    "SELECT forward_delay_sec FROM accounts WHERE id = ?1",
                    rusqlite::params!["old-account"],
                    |r| r.get(0),
                )?;
                let forwarded_to: Option<String> = conn.query_row(
                    "SELECT forwarded_to FROM calls WHERE call_id = ?1",
                    rusqlite::params!["old-call"],
                    |r| r.get(0),
                )?;
                let accounts: i64 =
                    conn.query_row("SELECT COUNT(*) FROM accounts", [], |r| r.get(0))?;
                let calls: i64 = conn.query_row("SELECT COUNT(*) FROM calls", [], |r| r.get(0))?;
                Ok((forward_to, delay, forwarded_to, accounts, calls))
            })
            .unwrap();

        assert_eq!(forward_to, "", "the new column starts empty");
        assert_eq!(delay, 0, "the new column starts at once");
        assert_eq!(
            forwarded_to, None,
            "a call that was written before the forwarding existed was not forwarded"
        );
        assert_eq!(accounts, 1, "the old account must survive");
        assert_eq!(calls, 1, "the old call must survive");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opening_twice_is_idempotent() {
        let dir = std::env::temp_dir().join(format!("qsoftphone-db-{}", uuid::Uuid::new_v4()));
        let path = dir.join("accounts.sqlite");
        let db = Db::open(&path).unwrap();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO accounts (id, label) VALUES (?1, ?2)",
                rusqlite::params!["a", "A"],
            )?;
            Ok(())
        })
        .unwrap();
        drop(db);

        let db2 = Db::open(&path).unwrap();
        let count = db2
            .with_conn(|conn| {
                let n: i64 = conn.query_row("SELECT COUNT(*) FROM accounts", [], |r| r.get(0))?;
                Ok(n)
            })
            .unwrap();
        assert_eq!(count, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
