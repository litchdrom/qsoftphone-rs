//! Application settings — the JSON file next to the app data.
//!
//! Accounts are *not* here; they live in SQLite
//! ([`crate::storage::AccountStore`]). This file holds the
//! app-level preferences that have no place in an account row.
//!
//! Port of the C++ `Config` (`src/config/Config.h`), minus the
//! account array.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::model::status::{DEFAULT_COLOUR, DEFAULT_STATUS_ID, StatusDefinition};

/// The auto-answer settings.
///
/// The whole application: every account answers by itself, or none of
/// them does. A setting that is on one account and off on another is a
/// setting nobody can remember.
///
/// The C++ had no auto-answer at all — the user picked the call up —
/// so this is a new thing rather than a port.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AutoAnswerConfig {
    /// Whether incoming calls are answered by themselves.
    pub enabled: bool,
    /// How long the call rings before it is answered, in seconds.
    ///
    /// Zero = at once: the caller does not hear a ringtone at all.
    /// Anything else is the number of seconds the caller waits before
    /// the call is picked up — the way a PBX's "answer after" works.
    pub delay_sec: u32,
    /// The header the INVITE has to carry.
    ///
    /// Empty = **unconditional**: every incoming call is answered.
    ///
    /// The name is matched without regard to case, because a header is
    /// a header: `X-Auto-Answer` and `x-auto-answer` are the same
    /// header.
    pub header: String,
    /// The value the header has to have.
    ///
    /// Empty = any value will do: the header has to be **there**, and
    /// that is all. This is how a PBX says "this one is for the
    /// agent" — `X-Auto-Answer: agent-3` — without the softphone
    /// having to know what an agent is.
    pub header_value: String,
}

impl AutoAnswerConfig {
    /// Whether the INVITE with these headers is to be answered.
    ///
    /// The header is matched without regard to case, and the value only
    /// when one was asked for.
    pub fn header_agrees(&self, headers: &[(String, String)]) -> bool {
        let name = self.header.trim();
        if name.is_empty() {
            // Unconditional: every call is answered.
            return true;
        }
        let wanted = self.header_value.trim();
        headers.iter().any(|(header, value)| {
            header.trim().eq_ignore_ascii_case(name)
                && (wanted.is_empty() || value.trim().eq_ignore_ascii_case(wanted))
        })
    }
}

/// The settings document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppConfig {
    /// Schema version, for future migrations.
    pub version: u32,
    pub logging: LoggingConfig,
    pub audio: AudioConfig,
    pub media: MediaConfig,
    pub video: VideoConfig,
    pub network: NetworkConfig,
    pub ui: UiConfig,
    /// Whether incoming calls are answered by themselves.
    ///
    /// The whole application: every account answers, or none does.
    pub auto_answer: AutoAnswerConfig,
    /// The account the UI should select at startup.
    pub active_account_id: Option<String>,
    /// The status every account is put back into when the app closes.
    ///
    /// Empty = every account keeps the status it was in, and the app
    /// starts the next morning where the evening left it.
    ///
    /// The reset is **silent**: the action of the status does not run
    /// and its start script does not run either. The app is closing —
    /// the capture of the status that is being left has already stopped
    /// — and a capture that starts on the way out is a capture nobody
    /// asked for.
    pub restore_status: String,
    /// The statuses an account can be put into.
    ///
    /// The list is **global**: every account uses these, and each of
    /// them carries a colour and a hook of its own. The three that
    /// come with the app — Ready, Online and Pause — are the start of
    /// the list rather than the whole of it.
    pub statuses: Vec<StatusDefinition>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: 1,
            logging: LoggingConfig::default(),
            audio: AudioConfig::default(),
            media: MediaConfig::default(),
            video: VideoConfig::default(),
            network: NetworkConfig::default(),
            ui: UiConfig::default(),
            auto_answer: AutoAnswerConfig::default(),
            active_account_id: None,
            restore_status: String::new(),
            statuses: StatusDefinition::built_ins(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LoggingConfig {
    /// `tracing` filter directive used when `RUST_LOG` is unset.
    pub level: String,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: "info".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioConfig {
    pub speaker_volume: f32,
    pub microphone_volume: f32,
    pub ringtone_volume: f32,
    pub ringback_volume: f32,
    /// Path to a WAV file. Empty = the bundled default.
    pub ringtone_file: String,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            speaker_volume: 0.8,
            microphone_volume: 0.8,
            ringtone_volume: 0.9,
            ringback_volume: 0.7,
            ringtone_file: String::new(),
        }
    }
}

/// The media settings.
///
/// The C++ kept the codec priorities in the `media` section of the
/// config file, under `audio`. They are global there, and they are
/// global here: the codecs are what the *softphone* speaks, not what
/// one account speaks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MediaConfig {
    /// The codecs to offer, in preference order — `PCMU`, `PCMA`,
    /// `G722`, `opus`.
    ///
    /// The first one is the one the peer is asked for; the peer may
    /// answer with another one of these, and then that one is used.
    pub codecs: Vec<String>,
    /// The microphone to use. Empty = the system default.
    pub microphone: String,
    /// The speaker to use. Empty = the system default.
    pub speaker: String,
}

impl Default for MediaConfig {
    fn default() -> Self {
        Self {
            // G.711 first: they are what every peer has. G.722 is
            // there too, but a PBX has to be told to allow it — and
            // the user can move it to the front in the settings.
            //
            // Opus is last of all: it is offered, and a peer that
            // answers with it gets it, but a peer that offers several
            // gets the codec that is known to work against a real
            // PBX. The user can move it up in the settings.
            codecs: vec![
                "PCMU".to_string(),
                "PCMA".to_string(),
                "G722".to_string(),
                "opus".to_string(),
            ],
            microphone: String::new(),
            speaker: String::new(),
        }
    }
}

/// The video settings.
///
/// The codecs are global, as the audio ones are: they are what the
/// *softphone* speaks, not what one account speaks. The camera is a
/// device of the machine, and the machine has one set of cameras.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VideoConfig {
    /// The video codecs to offer, in preference order — `H264`.
    ///
    /// The first one is the one the peer is asked for; the peer may
    /// answer with another one of these, and then that one is used.
    pub codecs: Vec<String>,
    /// The camera to take the picture from. Empty = the first camera
    /// the machine has.
    pub source: String,
    /// Whether the camera is on.
    ///
    /// Off is the ordinary case: a call is a voice call until somebody
    /// turns the camera on. The picture is not offered at all when it
    /// is off, so a peer that has no video never has to say no.
    pub enabled: bool,
    /// The bit rate of the picture, in bits per second.
    pub bitrate: u32,
    /// The frame rate of the picture, in frames per second.
    pub framerate: u32,
    /// The width of the picture, in pixels.
    pub width: u32,
    /// The height of the picture, in pixels.
    pub height: u32,
}

impl Default for VideoConfig {
    fn default() -> Self {
        Self {
            // H264 is the only one this build speaks, so the list has
            // one name in it. It is a list all the same: the day a
            // second codec is added, it goes in here and nowhere else.
            codecs: vec!["H264".to_string()],
            source: String::new(),
            enabled: false,
            // A quarter of a megabit is a picture a person can be
            // recognised in, and it is what a softphone's video was
            // built for.
            bitrate: 256_000,
            framerate: 15,
            width: 640,
            height: 480,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NetworkConfig {
    /// Default transport for new accounts: `udp`, `tcp` or `tls`.
    pub transport: String,
    /// Default local port.
    pub port: u16,
    /// Whether TLS transports are offered.
    pub allow_tls: bool,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            transport: "udp".to_string(),
            port: 5060,
            allow_tls: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UiConfig {
    /// `dark` or `light`.
    pub theme: String,
    pub window_width: f32,
    pub window_height: f32,
    /// Which graphics backend the window is drawn with.
    ///
    /// * `auto` — the light one (OpenGL), and the modern one (wgpu) if
    ///   the machine has no usable OpenGL at all.
    /// * `gl` — OpenGL, through `eframe`'s glow backend.
    /// * `vulkan` — wgpu on Vulkan.
    /// * `dx12` — wgpu on Direct3D 12.
    ///
    /// The default is `auto`, and the default is the **light** path: the
    /// Vulkan and Direct3D backends of an AMD or an Intel graphics card
    /// load the driver's own shader compiler, and that compiler wants
    /// three hundred megabytes of its own before the window has shown
    /// anything. OpenGL draws the same window in a fraction of the
    /// memory.
    pub renderer: String,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            theme: "dark".to_string(),
            window_width: 1100.0,
            window_height: 700.0,
            renderer: "auto".to_string(),
        }
    }
}

impl AppConfig {
    /// Read the settings file.
    ///
    /// A missing file is not an error — the defaults are returned and
    /// the file is written on the next save. A *malformed* file is an
    /// error: silently replacing a user's settings with defaults
    /// would lose their configuration.
    pub fn load(path: &Path) -> Result<Self> {
        let mut config = match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| {
                Error::Message(format!(
                    "config file {} is not valid JSON: {e}",
                    path.display()
                ))
            })?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(Error::Io(e)),
        };
        config.repair_statuses();
        Ok(config)
    }

    /// Write the settings file.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let text = serde_json::to_string_pretty(self)?;
        write_atomic(path, text.as_bytes())
    }

    /// The status with this id.
    pub fn status(&self, id: &str) -> Option<&StatusDefinition> {
        self.statuses.iter().find(|status| status.id == id)
    }

    /// The status an account is in when its own status is not known.
    ///
    /// It is the **Ready** status: the state a phone is in when
    /// nobody has said otherwise.
    pub fn default_status(&self) -> StatusDefinition {
        self.status(DEFAULT_STATUS_ID)
            .cloned()
            .or_else(|| self.statuses.first().cloned())
            .unwrap_or_else(StatusDefinition::fallback)
    }

    /// The status the accounts go back into when the app closes.
    ///
    /// `None` when the user has not chosen one — every account then
    /// keeps the status it was in — and `None` when the status that was
    /// chosen is not in the list any more (the user deleted it).
    pub fn restore_target(&self) -> Option<&StatusDefinition> {
        let id = self.restore_status.trim();
        if id.is_empty() {
            return None;
        }
        self.status(id)
    }

    /// Make the statuses usable.
    ///
    /// A settings file is a document a user may edit by hand, and a
    /// hand-edited document is missing things:
    ///
    /// * a status with **no id** gets one made from its name, and one
    ///   with **no name** gets one made from its id;
    /// * two statuses with **one id** — the second one gets another,
    ///   because an id that says two things says nothing;
    /// * the three the app comes with are **put back** if they are
    ///   missing: they are what an account falls back to, and a list
    ///   without "Ready" is a list whose accounts are all in a state
    ///   that is not there.
    pub fn repair_statuses(&mut self) {
        let mut taken: Vec<String> = Vec::new();
        for index in 0..self.statuses.len() {
            let name = self.statuses[index].name.trim().to_string();
            let id = self.statuses[index].id.trim().to_string();
            let id = if id.is_empty() {
                StatusDefinition::id_for(&name, &taken)
            } else if taken.iter().any(|other| other == &id) {
                StatusDefinition::id_for(&id, &taken)
            } else {
                id
            };
            taken.push(id.clone());
            self.statuses[index].id = id;
            if self.statuses[index].name.trim().is_empty() {
                let fallback = StatusDefinition::name_from_id(&self.statuses[index].id);
                self.statuses[index].name = fallback;
            }
            if self.statuses[index].colour.trim().is_empty() {
                self.statuses[index].colour = DEFAULT_COLOUR.to_string();
            }
            if self.statuses[index].action.method.trim().is_empty() {
                self.statuses[index].action.method = "GET".to_string();
            }
        }
        // The built-ins are put back, and their names and colours are
        // kept for the ones that are there: the user may have renamed
        // "Ready" and that is their business.
        for built_in in StatusDefinition::built_ins() {
            match self
                .statuses
                .iter_mut()
                .find(|status| status.id == built_in.id)
            {
                Some(status) => {
                    if status.name.trim().is_empty() {
                        status.name = built_in.name.clone();
                    }
                    if status.colour.trim().is_empty() {
                        status.colour = built_in.colour.clone();
                    }
                }
                None => self.statuses.push(built_in),
            }
        }
    }
}

/// Write via a temporary file and a rename, so a crash mid-write
/// cannot leave a half-written config behind.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;

    // `rename` replaces the destination atomically on unix but fails
    // on Windows when the destination already exists.
    if cfg!(windows) && path.exists() {
        std::fs::remove_file(path)?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::status::{StatusAction, StatusHook};

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "qsoftphone-cfg-{}-{name}.json",
            uuid::Uuid::new_v4()
        ))
    }

    #[test]
    fn a_settings_file_of_an_older_build_still_opens() {
        // The file of a build that knew nothing about the graphics
        // backend: it has no "renderer", and the app has to open it and
        // pick the light one for itself.
        let config: AppConfig = serde_json::from_str(r#"{"version":1,"ui":{"theme":"dark"}}"#)
            .expect("the file did not open");
        assert_eq!(config.ui.renderer, "auto");
        assert_eq!(config.ui.theme, "dark");
        // And nothing about the status the app starts from: every
        // account keeps the one it is in.
        assert_eq!(config.restore_status, "");
        assert!(config.restore_target().is_none());
    }

    #[test]
    fn the_graphics_backend_is_kept() {
        let mut config = AppConfig::default();
        config.ui.renderer = "vulkan".to_string();
        let json = serde_json::to_string(&config).expect("the config did not serialise");
        let back: AppConfig = serde_json::from_str(&json).expect("the config did not come back");
        assert_eq!(back.ui.renderer, "vulkan");
    }

    #[test]
    fn the_status_the_app_starts_from_is_kept() {
        let config = AppConfig {
            restore_status: "pause".to_string(),
            ..AppConfig::default()
        };
        let json = serde_json::to_string(&config).expect("the config did not serialise");
        let back: AppConfig = serde_json::from_str(&json).expect("the config did not come back");
        assert_eq!(back.restore_status, "pause");
        assert_eq!(
            back.restore_target().map(|status| status.id.as_str()),
            Some("pause")
        );
    }

    #[test]
    fn a_status_that_is_not_there_any_more_is_no_restore_status() {
        // The user chose a status and then deleted it: the app must not
        // fall back to some other status behind their back.
        let config = AppConfig {
            restore_status: "gone".to_string(),
            ..AppConfig::default()
        };
        assert!(config.restore_target().is_none());
    }

    #[test]
    fn the_auto_answer_settings_are_kept() {
        let config = AppConfig {
            auto_answer: AutoAnswerConfig {
                enabled: true,
                delay_sec: 5,
                header: "X-Auto-Answer".to_string(),
                header_value: "agent-3".to_string(),
            },
            ..AppConfig::default()
        };
        let json = serde_json::to_string(&config).expect("the config did not serialise");
        let back: AppConfig = serde_json::from_str(&json).expect("the config did not come back");
        assert!(back.auto_answer.enabled);
        assert_eq!(back.auto_answer.delay_sec, 5);
        assert_eq!(back.auto_answer.header, "X-Auto-Answer");
        assert_eq!(back.auto_answer.header_value, "agent-3");
    }

    #[test]
    fn an_older_settings_file_has_no_auto_answer() {
        let config: AppConfig = serde_json::from_str(r#"{"version":1}"#).expect("the file opened");
        assert!(!config.auto_answer.enabled);
        assert_eq!(config.auto_answer.delay_sec, 0);
        assert!(config.auto_answer.header.is_empty());
    }

    #[test]
    fn the_header_decides_whether_a_call_is_answered() {
        // No header named: every call is answered. That is the
        // **unconditional** case, and it is the default.
        let unconditional = AutoAnswerConfig {
            enabled: true,
            ..AutoAnswerConfig::default()
        };
        assert!(unconditional.header_agrees(&[]));
        assert!(unconditional.header_agrees(&[("X-Anything".to_string(), "yes".to_string())]));

        // A header is named: it has to be on the INVITE.
        let config = AutoAnswerConfig {
            enabled: true,
            header: "X-Auto-Answer".to_string(),
            ..AutoAnswerConfig::default()
        };
        assert!(!config.header_agrees(&[("X-Other".to_string(), "agent-3".to_string())]));
        assert!(config.header_agrees(&[("X-Auto-Answer".to_string(), "any".to_string())]));
        // The name is a header's name: its case does not matter.
        assert!(config.header_agrees(&[("x-auto-answer".to_string(), "any".to_string())]));

        // A value is named too: it has to match.
        let with_value = AutoAnswerConfig {
            enabled: true,
            header: "X-Auto-Answer".to_string(),
            header_value: "agent-3".to_string(),
            ..AutoAnswerConfig::default()
        };
        assert!(with_value.header_agrees(&[("X-Auto-Answer".to_string(), "agent-3".to_string())]));
        assert!(with_value.header_agrees(&[("X-Auto-Answer".to_string(), "AGENT-3".to_string())]));
        assert!(!with_value.header_agrees(&[("X-Auto-Answer".to_string(), "agent-4".to_string())]));
        assert!(!with_value.header_agrees(&[("X-Auto-Answer".to_string(), String::new())]));
    }

    #[test]
    fn a_missing_file_yields_the_defaults() {
        let path = temp_path("missing");
        let config = AppConfig::load(&path).unwrap();
        assert_eq!(config.version, 1);
        assert_eq!(config.network.transport, "udp");
        assert_eq!(config.audio.speaker_volume, 0.8);
    }

    #[test]
    fn save_then_load_round_trips() {
        let path = temp_path("roundtrip");
        let config = AppConfig {
            active_account_id: Some("abc".into()),
            audio: AudioConfig {
                ringtone_volume: 0.25,
                ..Default::default()
            },
            ..Default::default()
        };
        config.save(&path).unwrap();

        let loaded = AppConfig::load(&path).unwrap();
        assert_eq!(loaded, config);
        assert_eq!(loaded.active_account_id.as_deref(), Some("abc"));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn saving_twice_overwrites_cleanly() {
        let path = temp_path("overwrite");
        let mut config = AppConfig::default();
        config.save(&path).unwrap();
        config.network.port = 5080;
        config.save(&path).unwrap();

        let loaded = AppConfig::load(&path).unwrap();
        assert_eq!(loaded.network.port, 5080);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_malformed_file_is_an_error_not_a_silent_reset() {
        let path = temp_path("broken");
        std::fs::write(&path, "{ this is not json").unwrap();
        assert!(AppConfig::load(&path).is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn unknown_fields_are_tolerated() {
        // A newer build's settings file must still open in an older
        // build rather than refusing to start.
        let path = temp_path("extra");
        std::fs::write(&path, r#"{"version":1,"somethingNew":42}"#).unwrap();
        let config = AppConfig::load(&path).unwrap();
        assert_eq!(config.version, 1);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_statuses_come_with_the_app() {
        let config = AppConfig::default();
        assert_eq!(config.statuses.len(), 3);
        assert_eq!(config.statuses[0].id, "ready");
        assert!(config.status("pause").is_some());
        assert!(config.status("busy").is_none());
    }

    #[test]
    fn a_settings_file_without_the_statuses_gets_the_defaults() {
        // The statuses are a section that came later: a file written
        // before it must still open, with the three that come with the
        // app in it.
        let path = temp_path("no-statuses");
        std::fs::write(&path, r#"{"version":1,"network":{"port":5080}}"#).unwrap();
        let config = AppConfig::load(&path).unwrap();
        assert_eq!(config.statuses.len(), 3);
        assert_eq!(config.network.port, 5080);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_statuses_survive_a_round_trip() {
        let path = temp_path("statuses");
        let mut config = AppConfig::default();
        config.statuses.push(StatusDefinition {
            id: "in a meeting".to_string(),
            name: "In a meeting".to_string(),
            colour: "#ff0000".to_string(),
            action: StatusHook::of(&StatusAction::Dial("101".to_string())),
            start_script: "start.exe".to_string(),
            stop_script: "stop.exe".to_string(),
            ..Default::default()
        });
        config.save(&path).unwrap();

        let loaded = AppConfig::load(&path).unwrap();
        assert_eq!(loaded.statuses.len(), 4);
        let meeting = loaded.status("in a meeting").expect("the status is there");
        assert_eq!(meeting.name, "In a meeting");
        assert_eq!(meeting.colour, "#ff0000");
        assert_eq!(meeting.action.value, "101");
        assert_eq!(
            meeting.enter_action(),
            StatusAction::Dial("101".to_string()),
            "the action is built from what the status carries"
        );
        assert_eq!(meeting.start_command(), "start.exe");
        assert_eq!(meeting.stop_command(), "stop.exe");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_hand_edited_status_is_put_right() {
        // A status with no name, a status with no id and two statuses
        // with one id: all of them are read, and all of them end up
        // saying one thing each.
        let path = temp_path("hand-edited");
        std::fs::write(
            &path,
            r#"{"version":1,"statuses":[
                 {"id":"","name":"Busy"},
                 {"id":"away","name":""},
                 {"id":"away","name":"Away again"}
               ]}"#,
        )
        .unwrap();
        let config = AppConfig::load(&path).unwrap();

        // The built-ins are back.
        assert!(config.status("ready").is_some());
        assert!(config.status("online").is_some());
        assert!(config.status("pause").is_some());

        // The nameless one got the name of its id.
        let away = config.status("away").expect("the status is there");
        assert_eq!(away.name, "Away");

        // The second one with the same id got an id of its own, and
        // kept the name it was given.
        let other = config
            .statuses
            .iter()
            .find(|status| status.name == "Away again")
            .expect("the second status is there");
        assert_eq!(other.id, "away-2");

        // And every id says one thing.
        let mut ids: Vec<&str> = config.statuses.iter().map(|s| s.id.as_str()).collect();
        let count = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), count, "two statuses share one id");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn an_empty_list_of_statuses_gets_the_defaults_back() {
        let path = temp_path("empty-statuses");
        std::fs::write(&path, r#"{"version":1,"statuses":[]}"#).unwrap();
        let config = AppConfig::load(&path).unwrap();
        assert_eq!(config.statuses.len(), 3);
        let _ = std::fs::remove_file(&path);
    }
}
