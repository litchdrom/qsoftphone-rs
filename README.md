# qsoftphone-rs

A Rust rewrite of **qsoftphone**, the desktop SIP softphone.

The C++/Qt implementation lives next door in `../qsoftphone` and is the
behavioural reference for everything in this repository. This crate is
not a port of its UI — it is a port of its *semantics*: the SIP
identity resolution, the call event contract, the history rules and
the transfer construction all have to behave identically, including the
bugs that have already been fixed there.

**Status: M6.2 complete.** The workspace builds, the test suite passes, the
app starts and exits cleanly, an account can be registered against a SIP
registrar with digest authentication (MD5 and SHA-256), and calls can be
placed and received over that registration — outbound INVITE, inbound
INVITE with an automatic 180 Ringing, answer, decline, hang up, and DTMF.
A call carries a voice: the RTP runs over a bound UDP port, G.711,
G.722 and Opus are all spoken, and the mute keeps the clock running. The codecs,
the sound card and the test sound live on a settings page, and the
history is in SQLite. The sound itself is continuous now: the playout
waits for a jitter buffer to fill, a lost frame is concealed, the
speaker is fed one value per *frame* rather than per channel slot —
which is what was playing the audio at double speed — and the playout
does **not** touch the pitch to chase the peer's clock, which is what
made it wobble. The sound card's callback no longer takes a lock, and
unregistering in the middle of a call ends the call and closes the
device instead of leaving it to the next one. Every call now says what
its media did. The history is a **table** — `dir | Number | Account |
Duration | Time | code | status`, with the legend above it — and its
timestamps carry the seconds, so a call that lasted twenty seconds no
longer reads as if it started and ended at the same instant. The status line goes
back to "Ready." when the call is over. The dialpad is in the **middle**
of the call page, and it does both jobs: it dials the number when the app
is idle and it sends the DTMF tones during a call. And a call with **no
microphone** — a remote session without a microphone redirection, a
machine with no sound card — still sends RTP silence, so the clock
keeps running and the call does not die. The window now **wakes up**:
the registration, the calls and the history appear when they happen
instead of when the mouse moves — and the window is drawn *when
something happens*, not ten times a second when nothing did (M6.18).
The settings page has an **echo test**: the microphone,
played back through the speaker — and it now **measures** rather than
guesses: a live level meter, the level in decibels, the names of the
devices it used, and a warning when the speaker is a headphone jack.
A call says how many frames it **sent**, and how many of those were
silence the sender had to make for itself. The call page holds **only
the calls that are up**. And the history's expanded details open **under
the row they belong to**, the way the C++ opens them — they used to be
drawn below the whole table, which put them off the screen in a history
of any length. And the user's own packet capture was read against
MicroSIP's call in the same file: there was **no loss at all** in either
direction, the echo that comes back is a faithful copy of the voice that
goes out, and the one thing that was different was the **marker bit** —
set on every single packet, where MicroSIP sets it once. It now marks
the start of a talkspurt, and nothing else. The **volume knobs** are
there too: the microphone's gain is applied for the first time, it goes
above unity as a preamp, and both directions have a knob — live on the
call page, and as the default in the settings. A call can now be
**transferred**: the **Transfer** control on the call page opens a
popup that sends a `REFER` — blind, to a new target, or attended, to a
consultation that is already up — and the peer reports the progress of
the new leg over `NOTIFY`s, which the banner on the call turns into
words. When the new leg is answered the original leg is **released**, so
the user is not left talking to the old peer under a banner that says
"Transferred". The softphone now makes **sounds of its own**: a call that
comes in **rings** — the ringtone is a WAV file of the user's or the
built-in tone, and both of them are picked in the settings, with a preview
button — and a call we made **rings back**, with a generated 440 Hz tone,
whenever the far end answers with a `180 Ringing` that carries no SDP, so
there is nothing to hear. A call that is still ringing can be
**redirected**: the incoming-call screen answers the `INVITE` with a `302
Moved Temporarily` and a `Contact` naming the target, so the call is
forwarded without ever being answered. And a status now carries an
**action** of its own — the dial that tells the PBX that the agent is
ready — **and** a **start script** and a **stop script** of the user's
own, so a screen capture starts by itself when the status changes,
stops when it changes back, and is stopped when the app closes. And the
window is **cheap** now: it is drawn when something happens rather than
ten times a second when nothing did, and the graphics backend is the
light one by default — the driver, not the softphone, was the 350
megabytes. See [Milestones](#milestones).

Two of the things that were wrong with it are right now: the **ringtone
can be per account** — the account editor has a file of its own, so two
lines can be told apart by the ring that comes for them — and the
**attended transfer puts the original leg on hold**, the way a phone
does, so the user hears the consultation and not the other party at the
same time. The panel also **follows the call that is up** now: a call
that has ended gives the panel up, and the keypad sends its tones to the
call the user is actually talking to.

---

## Quick start

```powershell
cargo build --workspace
cargo test  --workspace
cargo run   -p qsoftphone-app -- --smoke   # startup path only, then exit
cargo run   -p qsoftphone-app               # the GUI
```

`--smoke` runs the whole startup path (paths, settings, logging,
database) and exits 0 without opening a window. It is what CI and the
"does it start and exit cleanly" check use.

`--call <number>` places a call **without a window** and writes the
levels of the call to the log, once a second, and the numbers of the
media when it stops — for when there is nobody at the machine to listen
to it. `--seconds N` says how long the call should last and `--codec
NAME` forces the codec. See [M4.11](#m411--where-the-silence-is).

`--renderer gl|vulkan|dx12` draws the window with that backend for this
run, whatever the settings file says. The default is the light one
(OpenGL): the Vulkan and Direct3D backends load the graphics driver's
own shader compiler, and that compiler wants three hundred megabytes of
its own. See [M6.18](#m618--the-window-is-drawn-when-something-happens-and-the-graphics-driver-is-left-alone).

Set `QSOFTPHONE_HOME` to put every file under one directory — handy
for a portable install, and for testing without touching your real
profile:

```powershell
$env:QSOFTPHONE_HOME = "C:\tmp\qsoftphone"
```

**The dev build keeps no incremental cache.** `[profile.dev] incremental =
false` in the workspace `Cargo.toml`: the cache for this tree grows to
several gigabytes — egui, the font stack and the Windows bindings are
recompiled over and over, and every one of them leaves a cache behind.
A clean rebuild of this workspace takes about twenty seconds, and the
disk is worth more than the seconds it saves.

---

## Layout

```text
qsoftphone-rs/
├── Cargo.toml                     workspace + the pinned dependency set
├── Cargo.lock                     committed; the exact resolved tree
├── scripts/                       the user's own commands: the screen capture
│   ├── start-recording.ps1        starts the capture, unless it is running
│   ├── stop-recording.ps1         stops the capture, if it is running
│   ├── recording-status.ps1       says whether the capture is running
│   ├── dummy-run.ps1              starts nothing, and records that it ran
│   └── README.md                  how to wire them to a status, and how to check
└── crates/
    ├── qsoftphone-core/           no window, no sound card, no network
    │   ├── config.rs              the JSON settings file
    │   ├── error.rs               one error type for the crate
    │   ├── logging.rs             tracing -> rotating file + stderr
    │   ├── model/                 account, call event, history record
    │   ├── paths.rs               per-OS config / data / log dirs
    │   ├── sip/                   pure SIP functions (uri, identity, refer, headers)
    │   ├── storage/               SQLite: accounts, contacts, history
    │   └── wake.rs                the handle that says "draw the window again"
    ├── qsoftphone-media/          the media plane: RTP, G.711, G.722, Opus, the sound card
    │   ├── audio.rs               the microphone, the speaker, the resampling
    │   ├── codec.rs               G.711, computed rather than tabulated; G.722; Opus
    │   ├── jitter.rs              the jitter buffer: what arrived, in order
    │   ├── lib.rs                 the session: socket, negotiation, threads
    │   └── rtp.rs                 the UDP socket and the packets on it
    ├── qsoftphone-sip/            the SIP layer: transport, registration, calls
    │   ├── blf.rs                 the Busy Lamp Field: the subscriptions and the lamps
    │   ├── call.rs                placing, answering and ending calls
    │   ├── digest.rs              RFC 7616 interop with rsipstack
    │   ├── endpoint.rs            one endpoint per account, per transport
    │   ├── incoming.rs            answering what arrives on that endpoint
    │   ├── inspector.rs           the message inspector: digest + public address
    │   ├── registrar.rs           REGISTER / refresh / unregister
    │   ├── sdp.rs                 the SDP placeholder and the DTMF encoding
    │   ├── session.rs             one account's endpoint and the dialogs on it
    │   └── state.rs               what the UI needs to know, nothing more
    └── qsoftphone-app/            the binary
        ├── main.rs                startup order, --smoke
        ├── app.rs                 the egui shell
        ├── action.rs              what a status change does: a script, a query
        ├── history.rs             the call history, read on the runtime
        └── picker.rs              the native file dialog, on a thread of its own
```

The split is deliberate. Everything the brief calls out as a bug is a
pure function over strings, which is why it can be unit-tested without
a UDP socket, a GPU or a sound card. `qsoftphone-sip` is the only crate
that touches the network, and it never talks to the window: it reports
state over a channel that the UI drains at the top of each frame (§3).

---

## The stack, and what it costs

Pinned in the workspace `Cargo.toml`, locked in `Cargo.lock`.

| Crate | Version | Role |
|---|---|---|
| `rsipstack` | 0.7.9 | SIP transport, transactions, dialogs |
| `rtc` | 0.21.1 | RTP / SRTP / ICE / DTLS media plane |
| `cpal` | 0.18.2 | microphone capture and speaker playback |
| `nanoaudio-g722` | 0.1.1 | the G.722 wideband codec |
| `rusty-opus` | 1.1.1 | the Opus codec (M6.12) — pure Rust, no dependencies of its own |
| `ureq` | 3.5.2 | the HTTP client for the status hook (M6.13, M6.14) |
| `egui` / `eframe` | 0.37.0 | the UI (the glow/OpenGL backend by default, wgpu as the fallback — M6.18) |
| `rusqlite` | 0.41 | storage, `bundled` — SQLite is compiled in |
| `tokio` | 1.54.1 | the async runtime the SIP stack runs on |
| `tracing` | 0.1 | logging |
| `rfd` | 0.17.2 | the operating system's own file dialog (M6.4) |

### The dependency budget

The brief asks for a resolved tree under ~250 crates, assuming
rsipstack would be the bulk at 134.

**Measured, the real number is 321 package names** for the Windows target
(the Linux tree was 398 at M6.13 and grows by the same four crates M6.18
adds; it cannot be measured from this Windows machine). Four of those
are this workspace's own crates, so 317 are third-party packages. The
gap is not bloat — it is two subtrees the brief's estimate did not
account for:

| Subtree | Crates | Trimmable? |
|---|---|---|
| `rtc` | 141 | No — every sub-crate (dtls, ice, srtp, stun, turn, mdns, media, datachannel) is an unconditional dependency |
| `eframe` | 175 | No — `wgpu` alone is 69, and M6.18 added the `glow` backend beside it so that the light path is available without giving up the modern one |
| `rsipstack` | 64 | Yes — see below |
| `cpal` | 17 | No |
| `tokio` | 18 | No |
| `tracing-subscriber` | 23 | No |
| `rusqlite` | 9 | No |

`rtc` and `wgpu` together are 210 crates of pinned, non-negotiable
stack. There is no trim that reaches 250 without substituting the
stack, which the brief forbids.

The count is `cargo tree --workspace --prefix none --edges normal --target
x86_64-pc-windows-msvc`, unique package names. It moved from 303 to 304
when M1 added the `qsoftphone-sip` workspace member — the SIP crates
were already in the tree, because the app declared the whole pinned
stack from M0 so the budget would be measured against the final
dependency set rather than a moving target.

**M2 added no dependency at all.** The resolved tree for `c19bd90` (the
last M1 commit) and for the M2 tree is identical — same package names,
same versions. The call layer is built on rsipstack's dialog API, which
was already there.

**M3 added one package, on Linux only.** The history shows the wall-clock
time of a call, and the C++ shows local time, so the `time` crate's
`local-offset` feature is enabled. It needs `num_threads` — on Unix
only, because that is where the local offset can change under a running
program. The Windows tree is **unchanged**: 304 package names before,
304 after. `time-macros` was already in the tree.

**M4 added no third-party package at all.** The Windows tree went from
304 package names to 305 and the Linux tree from 384 to 385, and the
one package in each is `qsoftphone-media` — this workspace's own crate.
The third-party count is 301 on Windows and 381 on Linux, unchanged.
`bytes` is named directly by the media crate, but `rtc-rtp` already
depended on it.

**M4.1 added four packages: the G.722 codec and what it brings.**
`nanoaudio-g722` is the codec, `nanoaudio-core` holds the types it
shares, and `wide` + `safe_arch` are the SIMD helpers it uses on x86.
The lock file grew by exactly those four — 580 → 584 entries — and the
per-target tree by the same four: Windows 306 → 310, Linux 386 → 390.
(The counts in the paragraph above were taken with a command that
counts one fewer; the delta is the same.)

**M6.4 added one package: `rfd`, the native file dialog.**
`rfd` is what opens the operating system's own "pick a file" window,
the way the C++ opens Qt's `FileDialog`. The lock file grew by two
entries — 584 → 586 — and the per-target tree by **one package name**:
Windows 309 → 310, Linux 389 → 390. The extra lock entry is
`pollster 0.4.0`, which `rfd`'s Linux portal backend wants; the tree
already had a `pollster` (1.0.1), so only the name count moved.

What `rfd` brings with it is almost nothing, because it is almost
nothing: `log`, `raw-window-handle` and `windows-sys` were **already**
in the tree (eframe and winit need them), so on Windows the whole
cost is one crate that compiles against the COM `IFileOpenDialog` that
is already part of the operating system.

**M6.12 added one package: `rusty-opus`, the Opus codec.**
The lock file grew by exactly one entry — 586 → 587 — and the
per-target tree by exactly one package name: Windows 310 → 312, Linux
390 → 392. The one package is the codec itself: `rusty-opus` is a
pure-Rust port of libopus with **no dependencies of its own**, so
unlike G.722 (which brought three) and `rfd` (which brought one) it
costs exactly what it says.

The alternatives were looked at before this one was chosen:

| Crate | Why not |
|---|---|
| `opus-pure` 0.2.1 | needs Rust 1.88, and this workspace's floor is 1.85 |
| `opus-rs` 0.1.39 | a bigger API and an optional `libm` |
| `opus-decoder` | a decoder only — the encoder is the half that matters here |
| `libopus` (the C library) | an FFI dependency, a C toolchain and a build step — the whole point of the rewrite is that there is none |

`rusty-opus` 1.1.1 declares `rust-version = "1.85"`, which is exactly
this workspace's floor, so it raises nothing.

**M6.13 added six packages: `ureq`, the HTTP client.**
The lock file grew by exactly six entries — 587 → 593 — and the
per-target tree by six package names: Windows 312 → 318, Linux 392 →
398. The six are `ureq` itself, `ureq-proto`, `http`, `httparse`,
`utf8-zero` and `webpki-roots`.

The TLS underneath is `rustls`, which was **already in the tree** for
rsipstack — so what is new is the client and the root certificates it
trusts, and not a second TLS stack. The client is pure Rust, blocking
and small, and it is blocking on purpose: the action runs on a thread
of its own, so nothing waits for it, and a blocking client is simpler
than an async one. It declares `rust-version = "1.85"`, which is this
workspace's floor.

**The version is 0.17 and not 0.18, on purpose.** `rfd` 0.18
(published 2026-11-07) declares `rust-version = "1.92"`. Taking it
would have raised this workspace's floor from 1.85 to 1.92 — and
because clippy reads that floor, it would have turned **nine
pre-existing findings** in `qsoftphone-media` and `qsoftphone-core`
(`clippy::chunks_exact_to_as_chunks`, which asks for `as_chunks` — a
1.88 API) into build errors in a milestone that has nothing to do with
the media plane. 0.17.2 declares no floor of its own and brings the
same dependencies. The floor is still 1.85.

The features are trimmed per target:

```toml
[target.'cfg(target_os = "windows")'.dependencies]
rfd = { version = "0.17", default-features = false }

[target.'cfg(target_os = "macos")'.dependencies]
rfd = { version = "0.17", default-features = false }

[target.'cfg(target_os = "linux")'.dependencies]
rfd = { version = "0.17" }
```

`default-features = false` on Windows and macOS leaves out the Linux
portal backend and the Wayland parent-window support — neither of
which exists on those platforms. On Linux the defaults are kept,
because they are the **portal** backend (`xdg-desktop-portal`), which
is the one that needs no system libraries; the `gtk3` backend would
need GTK installed on the machine, which is a worse thing to ask of
a user than a portal that every modern desktop already speaks.

**What was trimmed.** `rsipstack` is built with `default-features = false`
and only `platform-tokio`, `std` and `rustls` enabled:

```toml
rsipstack = { version = "0.7", default-features = false, features = [
    "platform-tokio", "std", "rustls",
] }
```

Measured effect: **132 crates → 64, saving 68.** The brief's transport
list is udp/tcp/tls only, so the `websocket` feature
(`tokio-tungstenite`) and the `srv_lookup` feature
(`hickory-resolver` and its `idna` / `icu_*` tail) are dead weight.
Re-enable either in one place — the workspace `Cargo.toml` — and pay
the cost back.

**M6.30 added three packages: `tray-icon`, the system tray.**
The per-target tree grew by three package names: **Windows 321 → 324**.
The three are `tray-icon` itself, `muda` (the menu) and `keyboard-types`
(muda's one new crate). `crossbeam-channel`, `crossbeam-utils` and `dpi`
were **already** in the tree — the first through `tracing-appender`, the
last through winit — so the whole cost of a tray on Windows is three
crates and no new system library: the icon is the shell's own
`Shell_NotifyIcon`, and the menu is plain Win32.

The default features are **off**:

```toml
tray-icon = { version = "0.24", default-features = false }
```

They are the **Linux** tray (`libappindicator`, and with it `gtk`) and
`libxdo`, and this build does not pull GTK into the tree — the same
reason `rfd` uses the portal backend above. So the tray is a Windows and
macOS feature here; on Linux the icon cannot be made, the app says so in
the log, and the close button ends the app as it always did. The Linux
tree grows by `muda` and `keyboard-types`, and not by the GTK subtree.

The `common-controls-v6` feature of `muda` is **not** enabled either.
It swaps the *About* dialog of the menu for a `TaskDialog`, and that
call lives in the common controls **version 6** — loaded side by side,
and only with an application manifest. Without the manifest the loader
cannot find the entry point, and the program **does not start at all**:
the first build of this milestone died with `STATUS_ENTRYPOINT_NOT_FOUND`
before it drew anything. The menu itself is plain Win32 and needs
nothing of the sort.

The version is 0.24 and not 0.25 on purpose: 0.25 (published
2026-11-14) declares `rust-version = "1.90"`, which would raise this
workspace's floor from 1.85 — for a tray icon. 0.24.2 declares 1.73 and
brings the same crates.

**M6.31 added no package.** The tray's events are read from a queue of
the app's own instead of from the crate's channel, and everything that
happens while the app is in the tray moved from the drawing to the
app's *logic*. The Windows tree is still **324** package names.

**M6.32 added no package.** The call bar is an egui **child viewport** —
a native window of its own, made by egui and eframe — and what the user
does in it travels on a channel of the app's own. The Windows tree is
still **324** package names, measured the same way.

**M6.33 added no package.** The tray's menu moved to the right click,
which is a flag on the crate that is already there, and the minimized
window is read out of egui's own viewport state. The Windows tree is
still **324** package names, measured the same way.

**M6.34 added no package.** The `MESSAGE` request is built with
rsipstack's own `make_request`, the messages are stored with the
`rusqlite` that was already there, and the page is egui. The Windows tree
is still **324** package names, and the lock file is still **600**
entries — unchanged since the tray.

**M6.35 added no package.** The `message-summary` subscription is built
the same way the Busy Lamp Field's is — on rsipstack's own
`make_request` — the document is read by hand, and the indicator is
egui. The Windows tree is still **324** package names, and the lock file
is still **600** entries.

### Deviations from the brief's pins

* `rusqlite = "0.41"` — the brief said "0.3x"; 0.41 is the current
  release.
* `rsipstack` default features off — as above, with the cost measured.

---

## What is ported, and from where

Every rule below has a unit test. The C++ file it came from is named
so the two can be diffed by hand.

| Rule | C++ reference | Rust |
|---|---|---|
| URI user-part extraction, angle-bracket stripping | `src/core/sip/SipUri.cpp` | `sip::uri::sip_uri_user_part` |
| Bare number → routable URI against the registrar | `src/core/call/CallController.cpp` (`normaliseSipTarget`) | `sip::uri::normalise_sip_target` |
| §5.1 dialled number: header → Request-URI → To-URI | `CallController.cpp`, `src/core/call/AccountProfile.h` | `sip::identity::resolve_dialed_number` |
| §5.2 caller display name: header → contacts → URI user-part → Display Name | `CallController.cpp` | `sip::identity::resolve_caller_display_name` |
| §5.3 history stores the *remote* number, never the local AOR | `src/core/history/CallHistory.h`, `src/app/Application.cpp` | `model::history::CallRecord` |
| §5.4 180 Ringing on every inbound INVITE | `src/core/sip/SipEndpoint.cpp` | `qsoftphone-sip::call::handle_incoming_invite` |
| §5.5 hang up without a forced status code | `src/core/sip/SipCall.cpp` (`hangup`) | `qsoftphone-sip::call::CallManager::hangup` |
| §5.6 `Refer-To` construction, blind and attended | `src/core/sip/SipEndpoint.cpp` | `sip::refer`, `qsoftphone-sip::transfer` |
| §5.8 digest auth: MD5 + SHA-256, realm vs SIP domain | `src/core/sip/SipEndpoint.cpp` | `qsoftphone-sip::digest` |
| Header capture allowlist | `src/core/call/AccountProfile.h` | `model::account::AccountProfile::filter_headers` |
| The call event contract | `src/core/call/CallEvent.h` | `model::call_event::CallEvent` |

Deliberate differences from the C++:

* **The dialled-number header value is passed through the user-part
  extractor.** The C++ stores the raw header value; if the header
  carries `sip:7777@host` rather than `7777`, the C++ would show the
  whole URI. Extracting the user-part is a no-op for a bare number and
  correct for a URI.
* **Contact matching requires a 7-digit suffix.** The C++
  `ContactsService::bestMatchForPhone()` is still a TODO stub — it
  returns nothing — so there was no rule to copy. Seven digits is the
  shortest national significant number (ITU-T E.123); anything shorter
  matches far too many people.
* **`Refer-To` is built by hand, in the brief's exact form.** The C++
  delegates to pjsip's `Call::xfer` / `Call::xferReplaces`. The brief
  is explicit that the attended form carries `Replaces` as a URI
  parameter inside the `Refer-To` value — not as a separate `Replaces`
  header — and that the test suite expects exactly that. The *contents*
  of the parameter are the tagged form (§5.6's example is kept in the
  core and tested, but a PBX matches a dialog by all three of its
  identifiers — see [M5](#m5--transfer)).
* **The account's status button is new.** The C++ has no "Ready /
  Online / Pause" per account and no script runner; the whole feature
  was asked for in M6.13, and the C++'s own seam for it is §3's
  (`CallEvent` JSON and `AccountProfile.crm_preset_id`) — which is why
  the plugin kind is stored and reported as not-yet rather than
  pretended at.

### One conflict in the brief, resolved in favour of the C++

§5.3 says `remote_uri` is *"our own URI on an incoming call"*. The C++
disagrees, and agrees with itself everywhere:

* `src/core/history/CallHistory.h`: *"`remoteUri` is the full SIP URI
  as pjsip saw it (caller for incoming, callee for outgoing)"*.
* `src/app/Application.cpp:314-322`:
  `otherUri = outgoing ? ev.callee : ev.caller` — the **peer** side for
  both directions, with the comment *"For the URI line, we also pick
  the peer side"*.
* `src/ui/Dialer.qml` renders `remoteUri` as
  `asterisk@193.178.169.164` for incoming calls — the peer again.

The same section's load-bearing rule — *"`remote_number` is the SIP
peer's user-part, never our own extension"* — is the one the C++
satisfies, and the one that matters for redial. This crate therefore
stores the **peer** URI in `remote_uri`.

The brief's §5.1 requirement (*"store the resolved dialled number in
history and use it for redial"*) is met by a separate `dialed_number`
column, which is not in the C++ schema: under DID routing the peer may
identify itself as `asterisk` while the customer dialled `6666`, and
those are different numbers with different redial behaviour.

If a test suite insists on the literal reading of §5.3 bullet 2, the
change is one line in `model::history::CallRecord::new`.

### The event contract

`CallEvent` serialises to exactly the C++ `toJson()` shape:
snake_case names (`account_id`, `call_id`, `dialed_number`, …), the
same `type` strings (`call_incoming`, `call_outgoing_initiated`,
`call_ringing`, `dtmf`, …), and empty fields omitted rather than
serialised as blanks. The REST API, the CRM plugins and the webhook
dispatcher are all downstream of this stream and never talk to the SIP
layer directly.

---

## M1 — Registration

### What happens

1. The user picks an account and presses **Register**.
2. `RegistrationManager::start` spawns a task on the tokio runtime. The
   UI thread does nothing else — it never waits for the network (§3).
3. The task opens one endpoint for that account — its own socket, its
   own transport, its own Via branch space — and sends a REGISTER with
   `Expires: 300`.
4. A registrar that wants credentials answers `401` with a
   `WWW-Authenticate` challenge; the client answers with the digest and
   retries with a bumped CSeq.
5. On `200 OK` the **granted** expiry is read back (`Expires` may be
   less than what was asked for) and the account is reported as
   registered.
6. The task then sleeps until the refresh is due and registers again.
   Failures back off instead of hammering the registrar.
7. **Unregister** sends a final `REGISTER` with `Expires: 0` and then
   stops the loop.

The state changes travel over an unbounded channel; the UI drains it at
the top of every frame and caches it. The window never polls the SIP
stack and never blocks on it.

### The SHA-256 spelling problem

This is the one place where rsipstack 0.7.9 and RFC 7616 disagree, and
it is worth stating plainly because it is not a cosmetic difference.

RFC 7616 §3.4 names the algorithms `MD5`, `SHA-256` and `SHA-512`.
rsipstack's `Algorithm::try_from`
(`src/sip/headers/auth.rs:33-49`) only accepts `MD5`, `SHA256` and
`SHA512` — the **unhyphenated** spelling. The rejection is not a soft
one: `WWW-Authenticate: Digest ... algorithm=SHA-256` fails to parse
*as a whole header*
(`src/sip/headers/typed/www_authenticate.rs:44-46`), so a registrar
that uses the RFC spelling could not be registered against at all.

`qsoftphone-sip::digest::DigestInterop` closes that gap from the
outside, as an endpoint-level `MessageInspector`:

* **on the way in**, the challenge's algorithm token is rewritten into
  the spelling rsipstack's parser accepts (`SHA-256` → `SHA256`);
* **on the way out**, the `Authorization` header gets the server's own
  token back (`SHA-256`), because RFC 7616 §3.4.1 has the client echo
  the algorithm the server named.

The digest itself is still computed by rsipstack — only the label on
the packet is rewritten. The rewrite is idempotent, which matters
because rsipstack applies `after_received` twice (once when the message
arrives, once when it is handed to the transaction).

**The limitation, stated plainly.** rsipstack's *typed* `Authorization`
parser has the same gap, so an rsipstack-based **server** cannot verify
a client that echoes the RFC spelling. Our client is unaffected against
real servers — Asterisk, Kamailio and OpenSIPS all accept the token
they themselves named — but this crate cannot be used as a
SHA-256 registrar that insists on `algorithm=SHA-256` being echoed
literally. Fixing it properly means patching rsipstack's `Algorithm`
parser, not patching around it here.

### The requests that arrive on the endpoint

rsipstack hands every incoming request that has no matching transaction
to the endpoint's `incoming_transactions()` channel. M1 had nothing
reading that channel, so **every OPTIONS was silently dropped**.

That matters more than it sounds. Asterisk pings a registered endpoint
with SIP OPTIONS; a UA that does not answer is marked *unreachable* by
the server, and the calls that follow fail even though the
registration itself looks perfect. The symptom is exactly
"it registers, and nothing else works".

`qsoftphone-sip::incoming` owns that channel now:

| Request | Answer | Why |
|---|---|---|
| `OPTIONS` | `200 OK` | The registrar's keepalive. |
| `INVITE` without a To tag | `100 Trying`, then `180 Ringing` | A new call — M2 takes it over. |
| anything with a To tag | routed to its dialog | An in-dialog request: the BYE, the DTMF `INFO`, a re-INVITE. |
| anything else | `501 Not Implemented` | A status code beats a timeout. |

The response copies the request's Via, From, To, Call-ID and CSeq
(RFC 3261 §8.2.6) and carries a tag on the To header (§8.1.3.7), so
the transaction matches on the other side.

The To tag is also what tells a **new call** apart from an **in-dialog
request**: an initial request has no To tag, everything that follows in
the dialog has one.

### Transports

* **UDP** binds the configured port up front and falls back to an
  ephemeral one if the port is taken — a second copy of the app should
  not refuse to start.
* **TCP** dials the registrar on demand *and* listens on the local
  port. The listener matters: the registrar may open a **new**
  connection to the Contact instead of reusing the one we dialled out
  on, and that is how the keepalive arrives. The port is resolved
  before the listener is created, because the transport layer does the
  bind and the Contact has to name the port that was really taken.
* **TLS** has no listener. An inbound TLS connection needs a server
  certificate, and the account model has nowhere to put one — that is
  M6. A TLS account therefore only works for requests that arrive on
  the connection we dialled out on.

### Other M1 decisions

* **The SIP domain is not applied to the From/To URI yet.** rsipstack's
  `Registration` derives the Request-URI and the From/To headers from
  one server URI, so the registrar host is used for all three. The
  brief itself puts "SIP domain" in M6, and on a single-tenant PBX the
  two are the same. When an account has a domain set, a warning is
  logged — the domain is not silently ignored. This is the one line to
  change when M6 lands.
* **The refresh loop is ours, not `Registration::keep_alive`.** The
  callback `keep_alive` takes cannot reach back into the registration
  it is driving, and the loop needs the *granted* expiry rather than
  the requested one.
* **A busy SIP port is not fatal.** If the configured port is taken, the
  endpoint falls back to an ephemeral port and logs it — a second copy
  of the app should not refuse to start.

### If the server still cannot reach you

The registration succeeding and the calls failing are two different
problems, and the log tells you which one you have:

1. **`the transport is open`** — the local address and port the
   endpoint is listening on. If this is a private address, the server
   cannot reach you directly.
2. **What the server actually pings** is the Contact it bound, not
   that address. On Asterisk: `pjsip show endpoint <aor>` — look at
   `Contact:` and at `Status:`. `Unreachable` there means the
   qualify timer is failing.
3. If the Contact holds the *private* address, the registrar did not
   report the public one back. rsipstack takes the Contact from the
   Via's `received`/`rport` when the registrar sends them, so this is
   a `nat=` setting on the Asterisk endpoint, not a setting here.
4. The transport has to be **udp** for a complete setup today. TCP
   listens and answers, but a TLS endpoint has no listener, because an
   inbound TLS connection needs a server certificate and the account
   model has nowhere to put one.

### Editing an account

Selecting an account loads it into an editable form in the middle
panel: label, registrar, user, password, transport, domain, outbound
proxy and the two identity headers. **Save** writes it back, **Revert**
throws the changes away.

The account keeps its id and its creation timestamp, so editing is an
update and not a second account — the registration state, the call
history and everything else that hangs off the id stay attached.

The "add account" form on the left has its own draft. They used to
share one, which meant that typing a new account silently changed what
**Save** would write to the selected one. There is a test for that.

### Logging (§6)

Every log line carries the account id, and call lines carry the call
id. This is done with spans rather than by repeating the id at every
call site: `qsoftphone_core::logging::account_span` and `call_span`
build the spans, and the `Full` formatter prints the current span scope
and its fields on each line, so a line written inside the span is
automatically attributed.

```text
2026-10-27T01:12:04.118Z  INFO qsoftphone_sip::registrar: account{account_id="acct-m1-logging" user="104" registrar="127.0.0.1:5060"}: registered expires=300
```

The registration task runs inside the account span, so every line it
writes — including the ones from rsipstack itself — is attributable.

---

## M2 — Calling

### What happens

**Outgoing.** The user types a number and presses **Call**. `CallManager`
takes the number, turns it into a routable URI (a bare number is dialled
at the registrar, the way the C++ does it), and sends an INVITE with an
SDP offer. The dialog's state channel reports `180 Ringing` as
`call_ringing` and the `200 OK` as `call_answered`.

**Incoming.** A `100 Trying` goes out, then — **immediately**, before the
user has seen anything — a `180 Ringing`. A PBX that does not get one
aborts with `503`/`480` after its ringing timeout, so this is not a
nicety (§5.4). The call is reported to the UI, the incoming-call modal
opens, and the user answers or declines.

**Hanging up** never forces a status code (§5.5). The stack picks the
right one for the state and the role:

| State | Role | What goes out | Status |
|---|---|---|---|
| established | either | `BYE` | `200 OK` |
| early | the side that called | `CANCEL` | `487 Request Terminated` |
| early | the side that was called | `603 Decline` | `603` |

Those are the same three cases `pjsua_call_hangup` picks when the status
code is left at zero — see the C++ `SipCall::hangup()` and its comment.
Forcing `603` onto a normal hangup used to make every twelve-second call
show up in the history as "declined"; the same bug would have been easy
to port along with the code.

rsipstack's own `InviteDialog::hangup()` covers two of the three cases —
it cancels an early call of ours and it says `BYE` on a confirmed one —
but it is a **no-op for an early incoming call**, which has to be
declined instead. `CallManager::hangup` makes that third case explicit.

### The two rsipstack behaviours worth knowing

Both of these cost a rewrite to get right, and both are the sort of
thing that works in a unit test and fails on the wire.

**A response only reaches the wire if somebody drives the transaction.**
`InviteDialog::ringing`, `accept` and `reject` *enqueue* the response;
it is sent while `InviteDialog::handle(&mut tx)` is running. Without that
loop the 180 Ringing of §5.4 never leaves the machine. So the sequence
for an inbound call is: `send_trying()` → `get_or_create_server_invite`
→ `ringing()` → **spawn** `handle()`. The spawned loop is also what
answers the ACK and drives the in-dialog requests.

**The Contact has to name the public address.** rsipstack's
`build_local_contact` would produce `sip:104@0.0.0.0:5060`, and every
in-dialog request the peer sends — the BYE, a re-INVITE — would go
nowhere. `qsoftphone-sip::inspector::SessionInspector` therefore watches
the Via of any response for the registrar's `received`/`rport` and
exposes it as the session's `PublicAddress`. The outbound INVITE's
Contact and the inbound `200 OK` use it.

### The answer has to name a codec the offer listed

The first version of the answer was a fixed body: one PCMU stream.
Against a real Asterisk that is **wrong**, and the symptom is brutal —
Asterisk answers the `200 OK` with a `BYE` a millisecond later.

The reason is RFC 3264 §6: the answer may only use media formats the
offer listed. Asterisk's offer is

```text
m=audio 50344 RTP/AVP 8 101
a=rtpmap:8 PCMA/8000
a=rtpmap:101 telephone-event/8000
```

— G.711 **A-law** and telephone-event. A fixed G.711 µ-law answer
(`m=audio 4000 RTP/AVP 0`) names a format the offer never mentioned,
so the answer is invalid and the peer is entitled to tear the call
down. Asterisk does.

So the answer is built from the offer now: the codecs this build
speaks are looked for in what the peer offered, and the peer's own
payload type is echoed back. A peer that put µ-law on a dynamic
payload type gets that number back. When nothing is common the stream
is rejected with `m=audio 0` — RFC 3264's way of saying "no media" —
and the call itself stays up.

The offer lists both G.711 codecs, and deliberately **not**
`telephone-event`: there is no RTP yet, so negotiating RFC 2833 would
make the peer send the digits into a stream nobody reads. Without it
the peer falls back to RFC 4733, which this build can receive.

### The UI thread is not on the runtime

`eframe` owns the main thread and the SIP stack runs on a tokio runtime
of its own, so the thread that draws the window is **not** inside that
runtime. The window is not blocked — the runtime has its own workers —
but the thread-local runtime context is missing.

That matters because rsipstack drives the INVITE from a task it spawns
with `tokio::spawn`, and `tokio::spawn` panics when the calling thread
has no runtime:

```text
thread 'main' panicked at rsipstack-0.7.9/src/platform/mod.rs:92:5:
there is no reactor running, must be called from the context of a Tokio 1.x runtime
```

The panic is on the UI thread, and it happens *before* a single byte
goes out: the INVITE is built, the dialog is registered, and only then
does the spawn fail. The window dies with that message on stderr and
nothing in the log — which is exactly what the report looked like.

The fix is to enter the runtime's context around the call:

```rust
let runtime = self.handle.clone();
let (dialog, _handle) = {
    let _runtime = runtime.enter();
    session.dialog_layer.do_invite_async(option, state_sender)?
};
```

Nothing else in the UI thread needs it: `ringing()`, `accept()` and
`reject()` only queue a message on the dialog's channel, and the hangup
and the DTMF are already spawned on the runtime.

**This is the class of bug the loopback test could not see.** Every
outgoing-call test was a `#[tokio::test]`, which runs *inside* a
runtime — the one situation that never crashed. The regression test is
deliberately a plain `#[test]` that builds its own runtime and places
the call from outside it.

### The INVITE carries the credential

The REGISTER has always answered Asterisk's challenge with the
account's digest (§5.8). The **INVITE** did not: `InviteOption.credential`
was `None`, so a PBX that challenges the INVITE — and Asterisk does,
with the same `realm="asterisk"` — was treated as if it had sent the
final response. The dialog ended with `TerminatedReason::ProxyAuthRequired`
and the call died without ringing.

The credential now comes from the same place the registrar's does, so
the two cannot drift apart.

### The SDP is otherwise a placeholder

There is no audio in M2, and the SDP says so: one G.711 stream
(`PCMU` and `PCMA`) on a port that is not bound, `a=sendrecv`. The call
connects, the SIP trace is clean, and M4 replaces the whole thing with
the session `rtc` negotiated.
The call panel says so too, under the call that is up — "Media: not
connected — the RTP stack lands in M4" — so that a connected call is
not mistaken for a call with audio.

*(M4 replaced all of it: the port is bound, the RTP runs, and the UI
says what the media is doing.)*

### DTMF is RFC 4733 over `INFO`

RFC 2833 puts the digits in the RTP stream, which needs the media
plane. The signalling-only way to send a digit is an `INFO` request with
an `application/dtmf-relay` body (RFC 4733 §3), so that is what M2 uses:

```text
INFO sip:peer@host SIP/2.0
Content-Type: application/dtmf-relay

Signal=5
Duration=100
```

The body is built and parsed by `qsoftphone-sip::sdp`, and rsipstack's
own `parse_info_dtmf` is used to recognise it. M4 may switch to RFC 2833.

### The window

The window opens on the **Call** page: the dialer is at the top, the
calls are listed under it, and the account settings are a page away
rather than in the way.

```text
┌───────────────────────────────────────────────────────────────┐
│ 104 · 104@193.178.169.164:5161   Not registered  [Register]  │
├──────────┬────────────────────────────────────────────────────┤
│ ACCOUNTS │ [Call] [Account]              M2 — calling   v0.1.0│
│          │ Ready.                                            │
│  104     │ Number [ 6666               ]  [Call]             │
│          │ CALLS                                             │
│ + Add    │  ← Alice  connected                   [Hang up]   │
│  Remove  │    [1][2][3] [4][5][6] [7][8][9] [*][0][#]        │
└──────────┴────────────────────────────────────────────────────┘
```

The **Register** button is in the header, next to the state it
changes. A softphone that needs a trip through a settings form before
it can register is a softphone nobody uses — and that was the first
version's mistake: the whole account form sat above the dialer, and
the dialer was below the fold.

The dialer is only live for a **registered** account — a call needs an
endpoint to go out from, and the call layer refuses it if there is
none. The call panel follows the newest call that is not over, and
shows the resolved peer name, the dialled number, the last DTMF digit
and a hang-up button, with the DTMF keypad once the call is
connected. A call that is up also has a **Hold** button, and a call that
is on hold has a **Resume** one (M6.23). A call that arrives switches
the window to the call page.

The incoming-call modal is §5.7's rule: **it cannot be closed by the
user.** No close button, no click-outside-to-dismiss, no Esc — only
Answer and Decline end it. `egui::Modal` never closes itself:
`should_close()` is an opt-in the caller has to ask for, and this app
never asks. The modal is drawn from the call's state, so it disappears
when the call is answered or ends, and not before.

### The identity of an incoming call (§5.2, §5.3)

The caller's display name and the number the remote party actually
dialled are resolved when the INVITE arrives:

* the caller display name goes header → contacts → URI user-part → SIP
  Display Name, the same order as the C++;
* the dialled number goes header → Request-URI → To-URI. The
  **Request-URI** is the DID case — the PBX forwards `sip:6666@host` to
  our AOR — and it is the only way to tell `6666` from `104`;
* only the headers on the account's capture allowlist are kept.

### What is *not* in M2

* **No audio.** The media plane is M4; the SDP is a placeholder.
* **No call history.** The events are produced and shown, but nothing is
  written to SQLite yet — that is M3.
* **No transfer.** REFER is M5; `sip::refer` (the `Refer-To`
  construction) is already ported and tested, but nothing sends it.
* **The SIP domain is still not applied** to the From/To URI — M6, as
  noted above.

---

## M3 — History

### What happens

When a call ends, the app writes one row to the `calls` table, and the
history page shows it. The page is a search box, a row of direction
chips and the list. Each row shows the number, how long the call
lasted, when it happened and the SIP status code; expanding it shows
the full URI, the cause and the exact timestamps. The expanded row has
a **Redial** button.

### The semantics are §5.3's

* `remote_number` is the **peer's** user-part — the caller for an
  incoming call, the callee for an outgoing one. Never our own
  extension.
* `remote_uri` is the peer's URI on both sides. The event carries it:
  the C++'s `CallEvent` has `caller` and `callee` as **URIs**, and
  `Application.cpp` runs `sipUriUserPart()` over them to get the
  number. This tree had them as user-parts, which is enough to show a
  number but not enough for a history row — so they are URIs now, and
  the UI shows the user-part, exactly as before.
* `dialed_number` is the resolved dialled number (§5.1), and it is
  what a redial uses — for an **outgoing** call. For a DID-forwarded
  call the remote party is the PBX that forwarded it, and dialling the
  PBX back is not what the user means by "call them back".

  *(M4.1 made the redial direction-aware: an incoming call is called
  back on the **caller**, because the dialled number of an incoming
  call is usually our own extension. See
  [M4.1](#m41--codecs-the-sound-card-and-the-redial).)*

An incoming call that was never answered is stored as **missed**. The
C++ has the capability — `CallHistory::recordMissed` — but never calls
it, so its unanswered incoming calls land as plain "incoming" and
classify as "cancelled". A call **we** declined is not missed: the
user was there and said no, and the decline leaves a `603` behind.

### The result badge is the C++'s

`classify_result` is the port of `HistoryModel::classifyResult`, case
by case: a missed call is missed; an answered call that lasted is
completed; a local hangup before the answer is cancelled; and the rest
is read off the SIP status code — 486 is busy, 487 cancelled, 408 no
answer, 401/403/407/603 rejected, everything else 4xx and 5xx failed.

### The search

The C++ filters with a case-insensitive substring over the remote
number, the remote URI, the remote name and the hangup cause, and it
matches the SIP status code exactly — so "486" finds every busy call.
That is `HistoryStore::search`, and the direction chips narrow it
further. A `%` or a `_` in the search is a literal, not a wildcard.

### The database work is never on the UI thread

§6 says no blocking in the UI thread, ever, and SQLite is blocking
I/O. The UI does not touch the database for the history: it sends a
command over a channel, a task on the runtime does the work on tokio's
blocking pool, and the answer comes back over another channel and is
drained at the top of the frame (§3).

The account CRUD still runs on the UI thread. It is M0's code, and it
is one row on a button press rather than a query per keystroke — but
it is blocking I/O, and it should move to the same worker. It has not.

### What is *not* in M3

* **No recording.** The `recorded` column is there and always false.
* **No per-account filter.** Every row in the database is on the page.
  The account is stored with the row; filtering by it belongs with the
  rest of the settings, in M6.
* **No contact matching in the UI.** The rule is ported and tested in
  core (`Contacts::best_match_for_phone`, the seven-digit suffix of
  §5.2), but nothing calls it from the history yet.

---

| | Windows | Linux | macOS |
|---|---|---|---|
| config | `%APPDATA%\qsoftphone\config.json` | `$XDG_CONFIG_HOME/qsoftphone/config.json` | `~/Library/Application Support/qsoftphone/config.json` |
| data | `%LOCALAPPDATA%\qsoftphone\data\` | `$XDG_DATA_HOME/qsoftphone/data/` | `~/Library/Application Support/qsoftphone/data/` |
| logs | `%LOCALAPPDATA%\qsoftphone\logs\` | `$XDG_CACHE_HOME/qsoftphone/logs/` | `~/Library/Logs/qsoftphone/` |

Logs rotate daily: `qsoftphone.log.2026-10-26`. `RUST_LOG` overrides
the level from the settings file. Every line carries the account id,
and call lines carry the call id — see
[Logging (§6)](#logging-6).

SQLite lives in one file in the data directory: `accounts.sqlite`, with
the `accounts`, `contacts` and `calls` tables. The C++ keeps three
files (`accounts.sqlite`, `history.sqlite`, `contacts.sqlite`); there
is no reason for the split here, and `AppPaths` still knows the other
two paths for when there is.

---

## M4 — Media

### What happens

A call now carries a voice.

**Outgoing.** The media session binds a UDP port *before* the INVITE is
built, and the SDP names that port. The peer's `200 OK` carries its own
answer; the codec it chose and the address its RTP comes from are read
out of it. When the call is confirmed the microphone opens and the RTP
starts.

**Incoming.** The `200 OK` answers the peer's offer: the same codec the
offer listed, on the peer's own payload type, on our bound port. The
peer's RTP address comes from its offer. When the call is confirmed the
microphone opens and the RTP starts.

**Muting** either side does not stop the RTP. A muted microphone sends
the codec's silence code, so the RTP clock keeps moving and the peer
does not decide the stream has died and hang up. A muted speaker drops
what arrives, locally.

### The crate

`qsoftphone-media` is new, and it is the only crate that touches a
sound card.

```text
crates/qsoftphone-media/
├── codec.rs       G.711 µ-law and A-law, computed rather than tabulated;
│                  and G.722, which keeps a state
├── rtp.rs         the UDP socket and the RTP packets on it
├── audio.rs       the microphone, the speaker, the resampling, the tone
└── lib.rs         the session: the socket, the negotiation, the threads
```

### `rtc` is used for the packets, not for the whole stack

The brief pins `rtc` — "Sans-I/O WebRTC: RTP packets, codecs, SRTP. We
supply the transport." That is exactly how it is used here:
`rtc::rtp` supplies the packet format, the sequence numbers, the
timestamp and the G.711 payloader, and this crate supplies the UDP
socket.

The rest of `rtc` — ICE, DTLS, SRTP, SCTP — is **not** used. A SIP
phone has no use for a data channel, and its media is plain RTP: the
signalling already agreed the address and the codec. `rtc-sdp` is not
used either: the SDP that a SIP phone exchanges is not the SDP that
WebRTC exchanges, and the `rtc-sdp` model is built around ICE
candidates, DTLS fingerprints and media midpoints, none of which
belong in an offer to a PBX. The SDP stays in `qsoftphone-sip::sdp`,
where it already was, and it grew a parser for the peer's answer.

### G.711 is computed, not tabulated

The classic G.711 implementations carry two 256-entry lookup tables per
variant. They are generated here from the algorithm instead, which is
fewer lines and — more importantly — cannot disagree with the decoder.

The tests are exact, not approximate: **every one of the 256 µ-law bytes
and every one of the 256 A-law bytes survives a round trip** through
the encoder and the decoder, and the decoded curve is monotonic. (One
µ-law code is the exception: `0x7F` is the other spelling of zero, and
the encoder always writes `0xFF` for zero.)

### The sound card does not run at 8 kHz

G.711 is 8 kHz, always. A sound card is 44.1 or 48 kHz, almost always,
and it will not open at 8 kHz. So the audio is converted twice on every
call: 48 kHz down to 8 kHz on the way in, and 8 kHz up to 48 kHz on the
way out.

The down direction gets a crude low-pass for free: when the ratio is a
whole number — 48 kHz to 8 kHz is six to one — the samples of each
group are **averaged** rather than picked, which keeps the aliasing out
of the voice band. The up direction is a linear interpolation, because
there is nothing to alias.

The state carries across buffers, so a stream that arrives in pieces
comes out the same as one that did not. There is a test for exactly
that.

### The mute keeps the clock running

A muted microphone still sends RTP. It sends the codec's silence code —
`0xFF` in µ-law, `0xD5` in A-law — so the sequence numbers and the
timestamps keep advancing.

This is not a nicety. A peer that stops seeing RTP tears the call
down, and the symptom is a call that dies a second after the user
hits the mute button. The loopback test proves the clock keeps moving:
five muted frames arrive as five frames.

### The codec is picked, and it is remembered

The codec the next call offers is picked by the user, and it is kept in
the settings file — the `media` section, where the C++ kept the codec
priorities. The C++ let the user set a priority per codec and used the
order; here the order is the list, and the first entry is the one the
offer asks for.

*(M4.1 moved the picker off the call page and onto the settings page,
and turned it into a list with an order — see
[M4.1](#m41--codecs-the-sound-card-and-the-redial).)*

The peer has the last word: if it answers with another codec this build
speaks, that one is used, on the peer's own payload type.

### Two bugs the loopback test found

Both of these are the sort of thing that passes a unit test and fails
on the wire, and both were found by the end-to-end test rather than by
reading the code.

**The inbound queue was bounded in the wrong unit.** The bound was
written as "a hundred frames" and applied as "a hundred samples". A
160-byte frame was truncated to 100 bytes on arrival, and the peer heard
a clipped syllable. The bound is now in samples, and it is
`100 * 160` of them.

**The sending thread could not be stopped.** The sender waits on a
condition variable for a frame to send, and the wait was written to
loop until a frame arrived — the timeout was read and thrown away. The
thread therefore slept in the condvar forever, and `stop()` — which
joins it — hung with it. The hang showed up as a test binary that never
exited, which is a much better symptom than a call that never ends.

### The dependency cost: nothing

**M4 added no third-party package at all.** The Windows tree went from
304 package names to 305, and the Linux tree from 384 to 385, and the
one package in each is `qsoftphone-media` — this workspace's own
crate. The third-party count is 301 on Windows and 381 on Linux, the
same as after M3.

`bytes` is named directly by the media crate, because `rtc-rtp` packs
the RTP payload into it — but it was already in the tree, so naming it
costs nothing.

### What is *not* in M4

* **No NAT traversal on the media plane.** The signalling side already
  learned the public address from the registrar's `received`/`rport`
  echo, and the SDP advertises the public address. The RTP side does
  **not** yet: the port the SDP names is the local one, and a NAT that
  rewrites it will break the call. Symmetric RTP — sending from the
  port the peer's RTP arrived on — is not implemented either. `rtc` does
  ship ICE and STUN, and this is where they would be used.
* **No SRTP.** The RTP is in the clear, as SIP media normally is.
* **No RFC 2833.** The digits still travel as RFC 4733 over `INFO`.
  The offer deliberately does not list `telephone-event`.
* **No ringtone.** The C++ plays a WAV when a call comes in; this build
  does not yet.
* **No device picker.** The microphone and the speaker are the system
  defaults. The settings have the fields for them (`media.microphone`,
  `media.speaker`) and the media crate reads them, but the UI to pick
  them is M6.

*(M4.1 built the picker and put it on the settings page.)*

---

## M4.1 — Codecs, the sound card and the redial

Four things the user asked for, in one milestone, because they are
one thing: **the things that are not about one call.**

### The codec picker is off the call page

It was a combo box in the middle of the dialer, with two entries, and
it chose the codec the *next* call would offer. It is now a **list on
the settings page**, with an order:

```text
CODECS
  PCMU   G.711 µ-law, 8 kHz              [▲] [▼] [×]
  PCMA   G.711 A-law, 8 kHz              [▲] [▼] [×]
  G722   G.722, 16 kHz wideband          [▲] [▼] [×]
```

The order is the offer's order, and the list is kept in the settings
file — the `media` section, where the C++ kept its codec priorities.
It is **app-level**, like the C++'s: the codecs are what the softphone
speaks, not what one account speaks. (Per-account codecs are still on
the backlog; one account may only speak PCMU and another only PCMA.)

The peer still has the last word: if it answers with another codec this
build speaks, that one is used, on the peer's own payload type.

### G.722 — the wideband codec

**G.722 is 16 kHz of speech in 64 kbit/s**, and it is not a companded
codec like G.711: the signal is split into two sub-bands by a
quadrature mirror filter and each is coded with ADPCM. Two things
about it surprise everybody, and both are in RFC 3551 §4.5.2:

* the RTP clock rate is **8000 Hz**, not 16000 — the original
  recommendation had a historical error in it and the payload type kept
  the wrong number so that the two ends would agree;
* so the payload is **160 bytes** per 20 ms frame, exactly like G.711,
  and the RTP timestamp advances by 160, exactly like G.711.

**The RTP layer did not change at all.** The payloader is opaque bytes
(`rtc::rtp` even ships a `G722Payloader` alias of the G.711 one) and
the clock is the same 8 kHz. What changed is the codec: the frame is
320 samples instead of 160, the samples are 16 kHz instead of 8 kHz,
and the encoder and the decoder **keep a state** — an ADPCM decoder
that starts late, or out of step, produces noise.

So the media crate grew a per-codec description:

| | sample rate | RTP clock | frame samples | frame bytes | rtpmap |
|---|---|---|---|---|---|
| PCMU | 8000 | 8000 | 160 | 160 | `PCMU/8000` |
| PCMA | 8000 | 8000 | 160 | 160 | `PCMA/8000` |
| G722 | **16000** | 8000 | **320** | 160 | `G722/8000` |

And the encoders became objects instead of functions:

```rust
let mut encoder = Codec::G722.encoder();   // it remembers the signal
let frame = encoder.encode(&pcm);          // 320 samples in, 160 bytes out
let mut decoder = Codec::G722.decoder();   // and so does this
let samples = decoder.decode(&frame);      // 160 bytes in, 320 samples out
```

A muted microphone still sends — silence — and the silence goes
**through the encoder** like any other frame, so an encoder that keeps
a state stays in step with the decoder at the other end. G.722 has no
fixed silence code: the silence is whatever the encoder makes of a
frame of zeros.

### The codec was checked against the reference vectors

This is the part that matters. A G.722 codec that is self-consistent
but **not** the same as the one on the other end is worse than no codec
at all: the call connects, and the peer hears noise.

`nanoaudio-g722` is a Rust port of the CMU 1993 implementation — the
same code lineage as SpanDSP's `g722enc`/`g722dec`, and therefore the
same code Asterisk's `codec_g722.c` runs. It was checked against the
reference vectors that ship with `sippy/libg722`:

| vector | what it is | result |
|---|---|---|
| `pcminb.dat` → `pcminb.g722.out` | encode the reference PCM | SHA-256 **matches** |
| `pcminb.g722.out` → `pcminb.raw.16k.out` | decode it again | SHA-256 **matches** |
| `test.g722` → `test.raw.16k.out` | decode the reference stream | SHA-256 **matches** |
| `fullscale.g722` → `fullscale.raw.out` | decode a full-scale stream | SHA-256 **matches** |

Byte for byte, against the published digests. The round trip is good
too: 41–60 dB of signal-to-noise on a tone, once the 22-sample group
delay of the synthesis filter is taken into account.

Two other implementations were measured against it and **did not** match
byte for byte — one of them is a careful transcription of the ITU Blue
Book, and it disagrees with the CMU code on the first octet. That is
why the reference vectors, and not a round-trip test, decided it.

### The sound card and the test sound

The **Settings** page also holds the microphone and the speaker
pickers, and a **Test sound** button: a third of a second of 440 Hz
through the speaker, with a fade at each end so that it does not click.
It says whether the speaker works without anybody having to make a
call.

Both are **not** on the interface thread (§3). Reading the sound card's
devices opens the host and asks it what it has, and playing the tone
opens the device and waits for it; both happen on the runtime, and the
answer comes back over a channel and is drained at the top of the
frame.

The device names are persisted the way the C++ persisted them — the
friendly name — and an empty name means the system default.

### The redial calls the caller back

The bug the user reported: **a call from 6661 to 104 redialled 104**.

The dialled number of an incoming call is the number the caller dialled
to reach us, and when there is no DID in front of us that is *our own
extension*. Dialling it calls ourselves.

So the redial target is now the **peer**, and it is direction-aware:

* **outgoing** — the number that was dialled. For a DID-forwarded call
  the remote party is the PBX that forwarded it, and dialling the PBX
  back is not what the user means by "call them back" (§5.1).
* **incoming** — the **caller**, unless the resolved dialled number is
  something else than our own extension. That exception is the DID
  case: a PBX that forwards `sip:6666@host` to our AOR and puts the
  customer in a header, where the dialled number is 6666 and the peer
  is `asterisk`.

The C++ settled the same thing after the user clarified it: the history
shows the peer, and redial dials the peer.

The redial also goes out on **the account the call was on**, not on
whichever account happens to be selected now.

### The dependency cost: four packages

| package | what it is |
|---|---|
| `nanoaudio-g722` | the G.722 codec — MIT, pure Rust |
| `nanoaudio-core` | the types it shares — MIT |
| `wide` | the SIMD helpers it uses on x86 — MIT/Apache-2.0 |
| `safe_arch` | `wide`'s helper for the same |

The lock file grew by exactly those four: 580 → 584 entries. The
per-target tree grew by the same four — Windows 306 → 310, Linux 386 →
390 (`cargo tree --workspace --prefix none --edges normal --target …`,
unique names; the counts in the M4 section were taken with a command
that counts one fewer).

That is the price of not writing the codec ourselves, and it was worth
paying: the alternative was a hand-ported ADPCM encoder whose only
proof would have been its own round trip.

### What is *not* in M4.1

* **No Opus.** It needs a pure-Rust encoder (`opus-rs`, which brings
  `fearless_simd` and `libm` with it), the RFC 7587 RTP framing, and a
  **third-party `codec_opus` module on the PBX** — Asterisk does not
  ship one. It is the next codec, and it is a bigger job than G.722
  was.
* **No ILBC.** It is a third codec with the same shape of problem:
  `codec_ilbc` ships with Asterisk, but there is no pure-Rust ILBC in
  the tree to use.
* **No codec per account.** The list is app-level; the backlog item
  stands.
* **No ringtone.** The C++ plays a WAV when a call comes in, and
  synthesises a ringback tone for an outgoing one. The test sound is
  neither.

---

## M4.2 — The jitter buffer

### The bug

A call connected and the sound was broken — a "dithering" that came and
went, for G.711 and for G.722 alike. **Both codecs being wrong the
same way was the clue**: a codec fault does not look like that, and
G.711 and G.722 share no code at all below the RTP layer.

The fault was above the codecs, and it took two milestones to find it
all. **M4.2 is the first half**: there was no jitter buffer. **M4.3 is
the half that actually mattered**: the sound card's channels were
miscounted, and the audio was being played at double speed. Both had
to be fixed, and the second one is the one that made the noise.

The first half, then:

RTP is UDP. The peer sends a frame every 20 ms, and the sound card
takes what it is given, ten milliseconds at a time. Without a buffer
the speaker plays the ten milliseconds that have arrived and then goes
silent until the next packet — so every twenty milliseconds the sound
stopped and started again. The queue hovered between nothing and one
frame, and that is exactly what was reported.

The C++ never had the problem: pjmedia (pjsip 2.14) has a jitter buffer
in it, and the RTP goes through that. This build had the RTP and the
sound card, and nothing between them.

### What is in it now

Three things, and the first is the one that fixes the sound.

* **The playout waits for the buffer to fill.** The speaker stays
  silent until four frames — 80 ms — are waiting to be played, and then
  plays them steadily. That is the jitter delay: the time the audio
  spends in the machine so that a packet which arrives late does not
  leave a hole in it.

  *This is necessary, and it is not sufficient: see M4.3.*
* **A jitter buffer** (`media::jitter`) holds the frames that arrived,
  in sequence order, so a packet that took a detour is put back in its
  place and a packet that never arrives is noticed.
* **A lost frame is concealed** rather than dropped, because a decoder
  that skips a frame falls out of step with the encoder at the other
  end — and for G.722, which is ADPCM and keeps a state, that is noise
  for the rest of the call.

### Late is not lost

The distinction is the whole of a jitter buffer. A frame that has not
arrived yet may be on its way; a frame that has been given up on never
will be. So the buffer does not decide by itself — it hands out the
frame it is waiting for, and the playout comes back with "I have run
out of patience" when the audio it has left runs out.

* A frame that arrives **late but in time** is used. The playout waits
  for it as long as it has slack.
* A frame that **never arrives** — while the peer keeps sending — is
  concealed, and the decoder takes its step so that it stays in step
  with the encoder at the other end.
* A frame that never arrives **because the peer stopped sending** is
  not concealed at all. It is not a lost frame, it is the end of the
  stream, and inventing audio for it would be wrong. The playout goes
  silent, which is what silence is.

The rule is tested both ways: a peer that stops sending produces
nothing more, and a peer that skips a frame gets a concealment and
stays in step.

### The concealment, and why the obvious G.722 answer is wrong

G.711 has a silence code — 0xFF for µ-law, 0xD5 for A-law — and the
concealment is that code. G.722 has no silence code, and the two
obvious candidates are both traps. This was measured, not guessed:

| What is fed to the decoder | What happens |
|---|---|
| a frame of zeros | the high band's code 0 means "a large negative change" **and** carries the largest magnitude index, so the step size grows while it is fed — the sound is at full scale within a frame or two |
| the last frame, repeated | the step size follows the magnitude of the code, so a loud frame makes it grow with every repetition — measured peak 32,767 |
| **0xC0, repeated** | "no change" to both bands, with the *smallest* magnitude index there is, so both step sizes shrink: the decoder converges, the peak stays bounded, and the real frames bring the step sizes back |

The table is the codec's own — `LOW_MAGNITUDES`, `HIGH_MAGNITUDES` and
the level tables in `nanoaudio-g722` — and the numbers are the ones the
tests measure.

What a lost G.722 frame costs is honest: the decoder's estimate of the
signal is one frame out of date, and it catches up over the next few
frames (measured on a ramp: 13.8 dB, then 22.0 dB, then 31.7 dB of
signal-to-noise over the three frames that follow). G.722 is a
closed-loop codec, and a closed-loop codec cannot be resynchronised for
free. What it can do is stay bounded, and it does.

### The two clocks

The peer's packets are timestamped with *its* clock and the sound card
runs on *ours*, and the two drift against each other by a few hundred
parts per million — the difference between two independent sound cards.
Left alone, the buffer slowly empties and the sound breaks up again,
minutes into a long call, which is the worst possible time for it.

**M4.2 answered that by trimming the playout rate**: the playout played
very slightly faster or slower, by at most half a percent, according to
how the buffer's level was trending. The correction was slow, and it
followed the *average* level rather than the level of the moment, so one
late packet did not throw the rate about.

**That was wrong, and M4.4 removed it.** A rate change *is* a pitch
change, and the correction was not the gentle half-percent it was
meant to be: the buffer's level moves in whole frames, and a fast loop
over a signal that steps a whole frame at a time turns that into a
pitch wobble at the frame rate. Measured on a 400 Hz sine, the pitch
wandered and the sine's purity — how much of the output's energy is at
the frequency it is supposed to be at — fell from **1.000 to 0.17**.
That was the "dithering", and it was in this section, not in the
network.

What holds the clock difference now is the buffer's **slack**: four
frames, eighty milliseconds of difference between the two clocks. That
covers a peer's drift for the better part of a minute, and it does it
without touching the pitch. A clock recovery that does *not* touch the
pitch — a timestamp-driven playout, as pjmedia does it — is the next
piece of work and is on the [backlog](#backlog--low-priority).

### What the C++ does, and what this does not

The C++ goes through pjmedia's jitter buffer (`pjmedia_jbuf`), and it
is worth being precise about that one, because this build borrowed the
ideas and not the code:

* it is **frame-indexed** — a frame goes in at its own sequence
  number, so a frame that arrives out of order goes to its own slot;
* it has a **prefetch**: while the buffer is still filling up to the
  prefetch count it hands out "nothing yet", which is the same idea as
  this build's priming;
* the **prefetch is adaptive**: the buffer measures the burst level —
  the jitter it actually sees — and moves the prefetch with it, so the
  delay follows the network;
* a frame that never arrived is **reported as missing**, and the
  transport runs the concealment for it;
* when the buffer grows — which is what a difference in clocks does —
  it **discards** frames to shorten the latency again.

This build is fixed-depth (four frames) rather than adaptive, it is
level-driven rather than clock-driven, it conceals a lost frame in the
codec itself rather than in the transport, and — since M4.4 — it does
not trim the playout rate at all: the difference between the clocks is
absorbed by the buffer's slack rather than by changing the pitch. A
timestamp-driven playout, which is how pjmedia absorbs it without
audible artefacts, is still to come.

80 ms is a deliberate choice. ITU-T G.114 puts the one-way delay of a
telephone call under 150 ms, and a hole in the audio is worse than
delay. Making the depth adaptive, the way pjmedia does, is the obvious
next step — it would take the delay down to a few frames on a clean
network without giving up the margin on a bad one.

### The dependency cost: nothing

No new crate. The jitter buffer is a `VecDeque` and a sequence-number
comparison. (M4.2's rate correction was also a few lines on the
resampler; M4.4 deleted them.)

### What is *not* in M4.2

* **No RTCP.** The receiver does not hear the peer's reports, so it
  does not know the peer's idea of the jitter, and it does not send
  ours. The buffer's depth is fixed at four frames rather than
  negotiated.
* **No comfort noise.** A lost frame is concealed with the codec's
  own "no change", not with synthesised noise. On a link with real
  loss — a lossy mobile connection, say — a proper comfort-noise
  generator would sound better than silence.
* **No forward error correction.** Asterisk can be configured with
  FEC for G.722; this build does not ask for it and cannot use it.
* **No DTMF in the media plane.** RFC 4733 still goes out as SIP
  `INFO`, exactly as in M2.

---

## M4.3 — The sound card's channels

### The bug, again

The jitter buffer went in and the sound was **still** broken. The
report was the same as before: a "dithering" that came and went, for
both codecs.

And the clue that broke it open was this one: **the raw pcap plays
without distortion.** The payloads on the wire are good. So the fault
was not in the network, not in the codecs and not in the RTP — it was
in what the build did with the samples between the socket and the
speaker.

### What was wrong

The playback wrote **one resampled sample per channel slot**. The
device's buffer is *interleaved*: a frame is one sample per channel,
and the frames follow each other. A stereo card therefore wants one
value per **frame**, and it got one per **slot** — so the audio was
played at **double speed**.

The capture side had it right all along:

```rust
let frames = data.len() / channels;   // the microphone: one value per frame
for frame in 0..frames {
    let mut sum = 0.0;
    for channel in 0..channels { sum += data[frame * channels + channel]...; }
    capture.push(sum / channels as f32, &state);
}
```

The playback side did not:

```rust
for slot in data.iter_mut() {          // the speaker: one value per slot
    let value = playback.next(&state);
    *slot = T::from_normalised(value);
}
```

Which is why the capture never showed the fault, and why the *sent*
audio was clean in the pcap while the *received* audio was noise.

### Why it sounds like that

At double speed the voice is a chipmunk, and — this is the part that
made it "dithering" rather than merely fast — **the buffer can never
stay full**. Twice as much is taken out of the playout buffer as goes
into it, so it is empty almost all the time: the speaker plays a
fragment of audio, then silence, then the next fragment, as fast as
the packets arrive. That is a dither, and the fragments are the
missing bits.

The measurement is in the test, and it is not subtle: with the old
code, a stereo card starved the playout **44,876 times out of 48,000
samples — 94 % of the time.** With the fix: never.

It also explains why the jitter buffer could not save it. A buffer
cannot hold a level that is being drained twice as fast as it is
filled, and no amount of priming changes that.

And it explains why the test sound was fine: the tone is generated at
the card's own rate, so playing it at double speed is still a tone —
just the wrong one, and a warble rather than a clean 440 Hz. That is
fixed too, in the same way.

### The fix

`fill_output` walks the buffer **frame by frame** and gives every
channel of a frame the same value:

```rust
for frame in data.chunks_mut(channels) {
    let value = next();
    for slot in frame { *slot = T::from_normalised(value); }
}
```

The microphone and the speaker are now symmetric, and the audio moves
at the speed of the frames.

### The dependency cost: nothing

### What is *not* in M4.3

* **No per-device channel layouts.** Mono and stereo are handled; a
  device with more than two channels gets the mono signal in every
  channel, which is what a softphone wants anyway.
* **No loudness control.** The pcap plays at the peer's level and so
  does this; there is no gain stage between the socket and the card.
* **The decimating resampler still averages only on a whole-number
  ratio.** On a 44.1 kHz card the microphone's 44.100 → 8.000
  conversion goes through point sampling rather than an averaging
  filter, which is a weak low-pass. It is a quality wart on the
  *sent* audio, not the received, and the card here runs at 48 kHz —
  but a proper anti-aliasing filter belongs on that path.

---

## M4.4 — The pitch wobble

### The bug, a third time

M4.2 and M4.3 both went in to fix "the distorted sound" and the report
came back the same: *"Still have distorted sound. ANYHOW raw pcap plays
sound without distortion."* The pcap playing cleanly is the clue that
has held all along — **the payloads on the wire are good**, so the
fault is in what this build does with the samples between the socket
and the speaker.

M4.2 built the jitter buffer and M4.3 fixed the channel count, and
neither was enough. What was left was the **playout's own rate
correction**, which M4.2 had added and nobody had measured.

### What the correction did

M4.2 wanted the playout to follow the peer's clock, because the two
sound cards drift against each other, and it did it by trimming the
resampler's step by up to half a percent. The intent was a sixth of a
semitone — inaudible.

The problem is that the buffer's level moves in **whole frames**: it is
a count of frames waiting to be played, and it steps by one frame at a
time, at the frame rate. A control loop with a fast gain (0.02 per
callback) over a signal that steps a whole frame at a time does not
produce a small steady offset. It produces a **pitch wobble at the
frame rate** — the resampler's step is pushed up and down once per
frame, and the sound's pitch moves with it.

### The measurement

This is where M4.2 went wrong, and it is worth saying plainly: the
drift tests only checked that the buffer **did not run dry**. They
could not see a pitch that was moving. So M4.4 built the measurement
that could.

The **fidelity harness** drives the whole path — a sine wave into the
codec, through the jitter buffer, the decoder, the sample queue, the
resampler and out to a simulated 48 kHz stereo card — and measures the
output with a **Goertzel filter**, which picks out one frequency out of
a signal. The number it reports is the **purity**: how much of the
output's energy is at the frequency it is supposed to be at. A clean
sine is 1.000.

| | purity | fundamental |
|---|---|---|
| with the rate correction | **0.17** | 400.5 Hz (wandering) |
| without it | **1.000** | 0.248 of the expected 0.25 |

A wobble smears the phase, and a smeared sine has its energy spread
across a band — which is exactly what a purity of 0.17 says.

### The fix

**The rate correction is gone.** Deleted, not clamped: `Resampler::rate`
and `set_rate()`, `Playback::average_level`, and the three constants
that drove them (`MAX_RATE_TRIM`, `RATE_GAIN`, `LEVEL_SMOOTHING`).
`Playback::begin()` is now just the priming check — and, since M4.5,
the one place the callback takes the shared queue.

What holds the clock difference instead is the buffer's **slack**:
four frames, eighty milliseconds. That covers a peer's drift for the
better part of a minute, and it does it without touching the pitch.

The rule this milestone leaves behind: **any rate change is a pitch
change.** A jitter buffer that corrects a clock difference by changing
the playout rate is trading one artefact for a worse one.

### A constant shift is not a wobble

The purity metric has to distinguish the two, or it will fail a build
that is merely a fraction of a percent sharp. It does:

* the metric **searches** for the strongest frequency near the
  nominal one, so a build that sits at 400.5 Hz is still found, and is
  not a wobble;
* it takes the **worst** short window (200 ms), because a shift smears
  in a long window while a wobble smears in every window it touches.

### The tests

M4.4 replaced two drift tests that could only see "the buffer ran dry"
with seven that can see the audio:

* `the_audio_that_comes_out_is_the_audio_that_went_in` — the whole
  path, both codecs: purity above 0.98, the amplitude is right, and
  there is **no energy at twice the frequency** (which is what a
  double-speed playout looks like).
* `the_audio_survives_a_jittery_and_lossy_peer` — one frame in fifty
  lost, packets arriving early and late: less than 5 % silence, purity
  above 0.95.
* `the_pitch_does_not_move` — the dominant frequency, measured second
  by second, stays within 1 Hz of 400 Hz.
* `the_buffer_absorbs_the_difference_between_the_two_clocks` — thirty
  seconds of a peer that is 0.125 % slow: no underrun.
* `a_fast_peer_does_not_make_the_delay_run_away` — the other way
  round.
* `a_stereo_device_gets_one_value_per_frame` and
  `a_stereo_device_plays_the_audio_at_the_right_speed` — M4.3's
  regressions, kept.

The first of these was checked against the old code: **it fails** when
the rate correction is put back. That is what makes it a regression
test and not a description.

### The dependency cost: nothing

No new crate, and no new dependency of any kind. The measurement is a
Goertzel filter, which is a recurrence with two state variables.

### What is *not* in M4.4

* **No timestamp-driven playout.** The proper fix for the two clocks —
  what pjmedia does — is to play each frame at the time its RTP
  timestamp says, and to absorb a clock difference by discarding or
  repeating a sample *at the boundary* rather than by changing the rate
  of everything. That is the next piece of work and it is on the
  [backlog](#backlog--low-priority). Without it, a clock difference
  bigger than the buffer's slack — minutes into a long call, at a few
  hundred parts per million — will still empty the buffer.
* **The live call is still unverified.** The path is proved in
  simulation and the numbers are clean, but the failing call's pcap
  is not on this machine, so the real stream's loss and clock offset
  have not been replayed through it. The pcap turned out not to be
  needed: the log line that came with the report named the cause, and
  it was not in this section — see
  [M4.5](#m45--the-stale-call-and-the-real-time-callback).
* **No adaptive jitter depth.** The buffer is still a fixed four
  frames, so the delay is a flat 80 ms.

---

## M4.5 — The stale call and the real-time callback

### What the log said

The report came with a log line, and the log line is the clue:

```text
WARN qsoftphone_media::audio: the microphone reported an error
      error=A buffer underrun or overrun occurred.
```

That is `cpal`'s `ErrorKind::Xrun`. In cpal's WASAPI backend it is
emitted in exactly one place — when the capture buffer comes back with
the **`AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY`** flag, which the
Windows audio engine sets when *a client on that endpoint did not
consume its buffer in time*.

It is not a codec error and it is not a network error. It says the
sound card had more than one client, or that a client's callback
missed its deadline.

And it came with a second observation, which turned out to be the
same bug:

> if user do unregister in active call state — next call became stale
> and does corrupted mic. After full restart of the app — echo test
> passed.

A restart fixes it. That is the signature of **state that outlives the
thing it belongs to**.

### The stale call

Here is the chain, and every link is in the code:

1. `AccountSession` holds the media of that account's calls, in a map
   keyed by Call-ID.
2. The media is taken off the account in exactly one place:
   `forget_media`, and it is called from exactly one place — the
   `DialogState::Terminated` arm of the call's watcher.
3. **Unregistering does not terminate the dialog.** The registration
   task is cancelled, the endpoint's token goes, the transport dies —
   and the dialog layer never pushes `Terminated`, because the thing
   that would have pushed it is the thing that just died.
4. `SessionRegistry::remove()` — which exists, and which closes a
   session properly — **had no caller in production code at all**. Only
   a test called it.
5. So the account's session stayed in the registry with its media
   attached: the **microphone and the speaker stayed open**, and the
   RTP threads kept running and kept sending.

The next call then opened a **second** capture stream and a **second**
render stream on the same device. Two clients on one WASAPI endpoint
is exactly the situation the engine flags with a discontinuity, and
exactly the situation where the microphone's audio comes back
corrupted — and where the second render client leaves the first one
starved, which is what "hear nothing" is.

### The fix

* **Unregistering ends the account's calls.** `RegistrationManager::stop`
  removes the session from the registry, and removing a session now
  **closes** it: the token is cancelled, every media session is
  stopped, and the sound card is closed.
* **A closed account ends its calls.** The account's session has a
  `CancellationToken`, and the call's watcher waits on it beside the
  dialog's state channel. When the account goes away the watcher ends
  the call: the media is released and the interface is told the call
  ended, so it does not sit on the screen as a stale call.
* **The teardown does not wait for the network.** The final
  `Expires: 0` REGISTER is a round trip, and the user does not wait
  for it: the calls end and the devices close **now**, on the
  runtime — never on the interface thread (§6).

### The real-time callback

The second defect is separate, and it is worth being precise about
what it is: the sound card's callback took a **lock**.

The playback callback pulled its samples from the shared queue one at a
time, taking the mutex every time — thousands of times a second, in a
thread with a deadline. A lock is a kernel wait, and a kernel wait in
a real-time thread is a buffer overrun. It was not proved to be *this*
call's overrun, and this README does not claim it was: the stale call
is the proven cause. But a callback that blocks is a defect on its own
account, and the fix is the one the discipline demands:

* **The callback takes the queue once per callback**, not once per
  sample, and then works on its own copy. The per-sample path has no
  lock in it at all — the per-sample accessor is gone, so there is no
  way for it to come back.
* **The test for it is a test for the discipline**, not a description:
  a whole callback's worth of samples, and exactly **one** take of the
  queue.

### The call now says what it did

Every call used to end in silence, in every sense: there was no number
anywhere saying whether the audio had arrived, been lost, or run dry.
A call now logs what its media did when it stops:

```text
INFO qsoftphone_media: the call's media stopped
      received=1832 concealed=3 underruns=0
```

* `received` — the frames the peer sent.
* `concealed` — the frames that never arrived and had to be concealed.
* `underruns` — the samples of silence the speaker had to play, which
  is the number that says the sound broke up.

A call that ended in silence now says so, instead of having to be
guessed at from the outside. That is the measurement M4.2 and M4.3
both lacked.

### The dependency cost: nothing

No new crate. The token is `rsipstack`'s own `CancellationToken`, which
the registrar was already using.

### What is *not* in M4.5

* **Two concurrent calls still open two sound cards.** The stale call
  is fixed, but a user who genuinely places a second call while the
  first is up still gets two capture streams on the device. The C++
  had one sound card for the whole application; this build has one per
  call. That is a design difference, not a bug, and it is on the
  backlog.
* **The capture callback still takes a lock** — once per 20 ms frame,
  to hand the encoded frame to the sender. It is far better than the
  old playback path, but it is still a lock in a real-time thread; the
  proper answer is a lock-free hand-off, which is a bigger change
  than this milestone.
* **The jitter buffer is still a fixed four frames**, and the two
  clocks are still absorbed by its slack rather than by a
  timestamp-driven playout. See M4.4.

---

## M4.6 — The history row, the legend, and the remote session

Three things, and the third is the one that matters.

### The redial is in the row

The redial existed, but only inside the **expanded** row: a user had to
click "Details" to find the button they came for. It is now in the row
itself, next to "Details", and the expanded panel is for reading —
the full URI, the dialled number, the cause, the exact timestamps.

The target is unchanged and still correct: the **caller** for an
incoming call, the number that was dialled for an outgoing one (§5.1).

### The legend

The rows use an arrow, a colour and a bare number, and none of those
explain themselves: a `486` in the middle of a line means nothing to
anyone who has not read the code. There is now a key above the list:

```text
→ outgoing   ← incoming   OK  Missed  Busy  No answer  Rejected  Failed
a bare number is the SIP status code
```

The colours are not written twice. `CallResult::color()` lives in the
core crate next to `CallResult::label()`, and the legend and the rows
both ask it — so the key and the rows cannot drift apart.

### The remote session

> Some softphones has issue with sound passing rdp session. Could you
> try to prevent that issues.

**What Windows actually does**, and it is worth being exact because
the two directions behave differently:

* **Playback** is redirected by default. The sound the application
  plays comes out of the **client's** speakers.
* **Recording is not.** The microphone only appears in the remote
  session when the *connection* asks for it — "Remote audio recording
  → Record from this computer" in the client's settings, or
  `audiocapturemode:i:1` in an `.rdp` file — and when the policy on the
  machine allows it. Seeing a "Remote Audio" output device is **not**
  proof that there is a microphone.

So a softphone in a remote session can hear the other end and cannot
be heard, and the reason is a switch on the client. That is not
something an application can fix. What it *can* do is stop making it
worse, and say what is going on.

**The bug it was making worse: a call with no microphone sent
nothing at all.**

The module has always claimed that "a machine with no sound card is
not a reason to refuse the call: the RTP still runs, the peer still
hears our silence". That was **not true**. The sending thread waited
for a frame to arrive from the capture side, and with no microphone no
frame ever arrives — so the wire stayed empty. A peer that sees an
empty RTP stream treats the call as having no media, and a good many
of them hang up.

The sender now makes the silence itself, on the frame clock, when
there is no microphone:

* the sender waits one frame period (20 ms — every codec's frame is
  20 ms) for a frame;
* if one arrives, it is sent;
* if none arrives and there **is** a microphone, the frame is merely
  late, and the sender waits for it rather than put a hole in the
  middle of real audio;
* if none arrives and there is **no** microphone, the sender encodes a
  frame of silence and sends it.

The silence goes **through the codec's encoder**, like any other
frame — so a stateful codec (G.722, where the encoder's state *is*
the codec) stays in step with the decoder at the other end.

### The device fallback

A default endpoint that refuses to open is not the end of the road:
the next device is tried. A remote session's redirected endpoint is
often the one that refuses, and there is another one behind it.

A device the user asked for **by name** is still the only one tried.
If the user picked a headset and it is gone, opening the laptop's
microphone instead would be worse than useless: the user would not
know which microphone the other end was hearing.

### Saying so

* The **settings page** says what a remote session is and where the
  switch for the microphone is, and that the call still works — the
  peer hears silence and this end still hears the peer.
* The **call's status line** says why the microphone is missing, when
  it is missing because the session never brought one.
* The detection is `GetSystemMetrics(SM_REMOTESESSION)` — one call to
  `user32`, read once at startup.

### The dependency cost: nothing

No new crate. The Win32 call is a three-line `extern "system"` block
with `#[link(name = "user32")]`.

### What is *not* in M4.6

* **The microphone cannot be brought into a remote session by the
  application.** The switch is on the client and the policy is on the
  machine. What this build does is keep the call alive and say where
  the switch is.
* **The remote session has not been tested against one.** This machine
  is at the console, so the detection returns false here and the
  notice is exercised by a test that forces it on. The behaviour of
  the redirected endpoint itself is the operating system's, and the
  fallback covers the case where it refuses.
* **Two concurrent calls still open two sound cards** — see M4.5.

---

## M4.7 — The history as a table, the dialpad, and the timestamps

Four things were asked for, and one more turned up on the way.

### The history is a table

The rows are read **down the columns**, and a row of marks with nothing
to say what the columns are is not a table. The history page is now a
grid with a header:

```text
dir     Number      Duration   Time    code   status
◀       6661        1:35       09:07   200    OK
        Bob
▶       559         0:22       08:50   200    OK
        Alice
✗       7777        —          08:31          Missed
        Carol
```

The **legend stays above it** — it is the key to the marks and the
colours, and the columns do not explain them.

Three things follow from being a table:

* **The header is drawn even when there is nothing under it.** A table
  that grows a header once it has rows is a list that occasionally grows
  a header; and the empty state ("No calls yet.") goes *under* the
  header, where it belongs.
* **The expanded details go under the table, not inside the row.** A
  grid's columns are sized by their contents, so a full SIP URI in the
  "dir" column would make the whole table as wide as the URI. The
  details are for reading, and they read better under the table anyway.
* **The actions have no title.** "Redial" and "Details" are not a
  column of information; they are what you do with the row.

### The start and the end of a call

> Started: 30 Oct 2026, 08:26
> Ended: 30 Oct 2026, 08:26

The **data** was never wrong: the row's `started_at` and `ended_at` are
two different instants, and the duration column (00:22) said so. The
**format** was too coarse — the timestamps were printed to the minute,
so a call that lasted twenty seconds started and ended "at the same
time" on the page. A history that cannot tell you when a call ended is
a history that looks broken.

The stamp carries the seconds now:

```text
30 Oct 2026, 09:07:06
```

which is also what the C++ does — `Qt.formatDateTime(startedAt,
"yyyy-MM-dd HH:mm:ss")` in `src/ui/HistoryPanel.qml`.

### The status line goes back to "Ready."

"Hanging up…" was written to the status line when the hangup was
*requested*, and nothing ever wrote over it: the call ended, the row
landed in the history, and the status line went on saying that
something was still being hung up. A status line that lies about the
state of the app is worse than no status line at all.

The `CallEnded` event now puts it back to "Ready." — the same thing it
says when there is nothing to say.

### The dialpad, and the milestone note that was not information

The header of the call page carried the label "**M5 — settings**": the
build's own bookkeeping, telling the user which milestone the software
was at. It is of no use to a user, and it is gone.

In its place is the **dialpad**, on the right of the page header, where
the C++ has it on the dialer page (`src/ui/components/Keypad.qml`). It
is one keypad that does both jobs, exactly as the C++ describes it: *"it
dials numbers when idle and sends DTMF tones during the call"*. When a
call is up, the same keys send the tones; when the app is idle, they
dial the number.

(The header was the wrong place for it; **M4.8** moves it into the
middle of the page, where the C++ has it. See
[M4.8](#m48--the-keypad-in-the-middle-the-window-that-did-not-wake-up-and-the-echo-test).)

The separate DTMF keypad that used to live inside the call panel is
gone — there is one keypad now, not two.

### The arrow is drawn, not typed

The direction column used to be a character — `→`, `←`, `✕` — and the
pictures showed a **little empty box** in every row.

The reason is the font: egui's bundled proportional face (Ubuntu-Light)
has no arrows in it, and a character the font does not have is drawn as
a box. The C++ gets away with the same characters because Qt goes
through the platform's fonts, which do have them.

So the marks are **painted** — a triangle for the way the call was
going, a cross for a missed call — with the painter, in the direction's
colour. The character is still in the accessibility tree (a screen
reader says "rightwards arrow"), it is only not painted.

The colours live in the core crate next to the labels, as
`Direction::color()`, so the legend and the rows cannot drift apart —
the same rule as `CallResult::color()`.

### The pictures

This machine's desktop is locked, so its screen cannot be captured: the
window is never composited and both `CopyFromScreen` and `PrintWindow`
come back black. The pictures in this repository were therefore made by
**painting egui's own tessellation** — the shapes egui produced for the
frame, rasterised by hand — which needs no window, no GPU and no
unlocked desktop. That is scaffolding, not part of the application: it
is not in the tree.

### The dependency cost: nothing

No new crate, and no new file in the tree.

### What is *not* in M4.7

* **The expanded row's details are not in the row.** They are under the
  table, because a grid's columns are sized by their contents.
* **The keypad is only on the call page**, like the C++'s. It was in the
  header of that page in M4.7; **M4.8 moved it into the middle of the
  page**, where the C++ has it.
* **Two concurrent calls still open two sound cards** — see M4.5.

---

## M4.8 — The keypad in the middle, the window that did not wake up, and the echo test

Three things were asked for:

> The keypad is nice but why its not in the middle of the window?
> Also it starts working really slow.
> No my audio in echo test.

### The keypad is in the middle

It was in the **header** of the page, on the right, next to the page
buttons — which is where a status widget belongs, not a dialpad. The C++
has it in the middle of the dialer page, between the number and the
recent-calls list (`src/ui/Dialer.qml`), and that is where it is now:

```text
  Number  [6666            ]  [ Call ]

              [ 1 ] [ 2 ] [ 3 ]
              [ 4 ] [ 5 ] [ 6 ]
              [ 7 ] [ 8 ] [ 9 ]
              [ * ] [ 0 ] [ # ]

  CALLS
```

The centring is in the **content area**, not the whole window: the window
has an accounts panel down the left, and a keypad in the middle of the
*window* would sit under that panel. It is centred in the page the user
is looking at.

The header row is now the same height on every page, and the keypad only
exists on the call page — as in the C++.

### "It starts working really slow"

The complaint was not about the start. It was about the window **not
waking up**.

egui only draws when something asks it to. The things that change in this
app all arrive from **outside** egui — the registration state, the
incoming call, the call state, the media state, the history rows — and
nothing was ever asking egui to draw again. So the window sat on the
picture it had until the user happened to move the mouse: the status
line lagged behind the app, an incoming call did not appear until the
mouse moved, and the whole thing looked slow.

The app now asks to be drawn again, ten times a second:

```rust
ui.ctx().request_repaint_after(POLL);
```

A tenth of a second is quick enough that nothing is noticed and slow
enough that an idle window costs nothing. The request is made in
`draw()`, so the headless tests exercise it too — there is a test that
asserts the app asks for a repaint.

> **M6.18 replaced this.** The poll is still there, but it is once a
> second now, and it is only the safety net: the events **wake** the
> window, so it is drawn when there is something to draw. The ten-a-second
> poll was the reason an idle softphone cost a few percent of a core.

The **start** was measured rather than guessed, because "it starts
slowly" is a complaint that needs a number behind it. The app records
when it was started and logs the time to the first frame:

```text
the first frame was drawn millis=49
```

Forty-nine milliseconds — the window is up in a twentieth of a second. The
log line is in the log file from then on, so "it feels slow" can be
checked against a number instead of argued about.

### The echo test

> No my audio in echo test.

The settings page had a **test sound**: a 440 Hz tone through the
speaker, which says that the speaker works and nothing else. There was no
way to test the **microphone** at all, and the C++ has none either — its
`SettingsWindow.qml` offers a "Loopback self-test" and that is all.

The echo test is the microphone, played back through the speaker: you
speak, and you hear yourself. It is the only test of the sound card
that checks the microphone, the speaker **and** the two together, and it
is the only one a user can do alone — nobody has to be at the other end
to answer.

How it works:

* The capture callback takes the samples, mixes the channels down to one
  and pushes them into a queue.
* The playback callback takes them out of the queue and writes them to
  the speaker, resampling if the two devices do not run at the same rate
  — the same resampler a call's audio goes through.
* **The lock is taken once per callback**, never per sample. A real-time
  callback that takes a lock waits on a kernel object, and the wait
  shows up in the audio as an overrun.
* The queue holds **two seconds**. A playback that falls behind does not
  make the echo longer and later.
* The test runs for five seconds, on the runtime — never on the
  interface thread.

The sound card is a **shared resource**, and that is the rule the test
runs under: a call holds the microphone and the speaker, and a second
client on one endpoint is exactly what makes cpal report
`A buffer underrun or overrun occurred`. So the echo test **refuses to
run during a call**, and a call **refuses to start** while the echo test
is holding the card.

What it reports:

```text
Your voice came in; the loudest moment was -18 dB (Microphone Array into Headphone).
```

The **device names** are in the answer, and they are the point. A quiet
echo test is usually a test that ran on a device the user did not mean
to use: a laptop whose default speaker is called "Headphone" while the
headphones are unplugged plays into nothing at all, and the microphone
hears the room instead of the test. On the machine this was built on,
the default output is `Headphone (Realtek(R) Audio)` and the speakers
are `Speaker (Realtek(R) Audio)` — a difference that is invisible until
the report says which one it used.

The report has three cases, and they are different problems:

| The report says | What it means |
|---|---|
| "The microphone sent nothing at all" | the capture never ran — no microphone, or it was unplugged |
| "The microphone was silent — nothing came in" | the capture ran, and the room was quiet — you did not speak, or the microphone is muted |
| "Your voice came in; the loudest moment was −18 dB" | it worked |

If the card never answers at all, the button does **not** sit at
"Listening…" for ever: the test is given up on after thirty seconds and
says so.

Wear headphones. Without them the microphone hears the speaker and the
test howls — which is the loopback of a loopback.

### What was measured, on this machine

The sound card of this machine was exercised directly, with the real
function, not a mock:

```text
echo test finished in 5.37s: peak=0.007190 samples=240128 (-42.9 dBFS)
```

240,128 samples in five seconds is exactly the microphone's rate (48 kHz),
and the peak is the room's noise floor, because nobody was talking to
it. The capture half of the test is therefore **proven on real
hardware**.

The playback half runs at the right rate too — the output callback
delivered 96,000 samples a second (48,000 frames, two channels) — but
**the acoustic loop could not be closed here**: this machine's desktop
is locked, and the microphone did not pick up the speaker even with a
full-scale tone playing into it. Whether the sound actually comes out of
the speaker is therefore the one thing in this milestone that only a
person at an unlocked machine can say.

### The dependency cost: nothing

No new crate. The echo test reuses the resampler, the device picker and
the error type the calls already use.

### What is *not* in M4.8

* **The echo test does not loop the playback back into the microphone.**
  It is the user's own ears that judge the speaker, which is what makes
  it a test a user can do alone.
* **The settings page still offers "System default" as the speaker**, and
  on this machine that means the *headphone* endpoint. Choosing the
  speaker explicitly is the fix, and the report now shows which device
  was used.
* **Two concurrent calls still open two sound cards** — see M4.5.

---

## M4.9 — The microphone tells the truth, and the calls are the ones that are up

Two things were asked for:

> 1) Mic does nort work
> 2) can we keep that size on the screenshot.
>    a) remove calls section - it just waste the space.

And the log line that came with it:

```text
WARN qsoftphone_media::audio: the microphone reported an error error=A buffer underrun or overrun occurred.
```

### What "the microphone does not work" turned out to be

The complaint was that the **echo test showed nothing and no sound came
out**. The app could not say why, because it had nothing to say: it
counted the frames the peer sent and never counted the frames it sent,
and it reported the microphone as "silent" without saying how silent.

So it was measured, on this machine, with the real function:

| What was measured | What it says |
|---|---|
| The capture endpoint's state | **active**, not muted, 92 % |
| Windows' microphone permission | **Allow** (for console apps) |
| The samples the microphone delivered | **96,000 a second** — the right rate |
| The loudest sample it ever carried | **−48 dBFS** — and **−67 dBFS** at other moments |
| A full-scale tone on `Speaker (Realtek(R) Audio)` | the microphone's peak moved by **0.4 dB** |
| A full-scale tone on `Headphone (Realtek(R) Audio)` | the microphone's peak moved by **0.1 dB** |
| The speaker the app is using | `Headphone (Realtek(R) Audio)` — **a headphone jack** |

So: nothing is blocking the microphone, the microphone is delivering
samples at the right rate, and it is hearing **nothing**. And the
speaker the app is playing into is a **headphone jack**, which is
silent unless something is plugged into it.

That is two different things, and the app said neither of them.

### The echo test now shows the level

The report was a yes/no — "the microphone was silent" — which is the
one answer that helps nobody. A quiet room and a voice two metres away
are at the same level, and "silent" says nothing about which one it was.

It is now a **number**, in decibels:

```text
The microphone heard nothing: it stayed at -67 dB (Microphone Array (AMD Audio Device) into Headphone (Realtek(R) Audio)).
If you spoke, the microphone is muted or the wrong input is picked.
```

```text
Something came in; the loudest moment was -18 dB (Microphone Array (AMD Audio Device) into Speaker (Realtek(R) Audio)).
```

And while the test runs there is a **level meter** — the live level of
the microphone, with the peak held beside it:

```text
Listening…
▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓░░░░░░░░░░|  -21 dB
Speak now. If the bar does not move, the microphone is muted or the wrong input is picked.
```

The meter is the actual test. The number cannot say *whose* voice it
was; the meter can, because the user speaks and watches it move. **If
the bar does not move when you talk, the microphone is not working** —
and no amount of waiting will change that.

The scale is **−60 dB to 0 dB**, because that is the range a voice
lives in: −60 dB is the floor of a quiet room, and 0 dB is as loud as
it can get without clipping.

### The headphone jack is named

A headphone endpoint with nothing plugged into it is the commonest
reason a test is silent, and the name is what says so:

```text
The speaker is 'Headphone (Realtek(R) Audio)'. If nothing is plugged into it, there is no sound.
```

It is a guess from the name, and it is only used to say something
helpful.

### The overrun is not an error

The line the user pasted:

```text
the microphone reported an error error=A buffer underrun or overrun occurred.
```

is cpal's way of saying that Windows' audio engine flagged the capture
buffer with `AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY`. On this machine
it arrives **once, when the stream starts, on every device** — the
engine's buffer was already full before the client attached to it — and
the audio carries on.

It was logged as a warning about a device, which is what it looks like
when something is wrong and is not what it is. It is now said as what
it is:

```text
INFO qsoftphone_media::audio: the device reported a buffer overrun; the audio carries on
```

### The frames that went out are counted

The call's summary counted what came **in** and said nothing about what
went out, so a call in which the microphone produced nothing looked
exactly like a call in which the microphone worked:

```text
the call's media stopped received=1358 concealed=12 underruns=3714
```

It now says both, and it says which of them was silence the sender had
to make for itself:

```text
the call's media stopped received=1358 sent=1358 sent_silence=0 concealed=12 underruns=3714
```

`sent_silence` is the one that matters: it is the number of frames the
sender made **because there was no microphone to make them**. A call
with `sent_silence=0` had a microphone, whatever the levels say.

### The calls section holds the calls that are up

The call page listed **every call it had ever seen**, finished ones
included, which is why it was a section that wasted space: a row of a
call that ended ten minutes ago cannot be answered or hung up, and the
history — which can be searched, expanded and redialled — has its own
page.

It now holds **only the calls that are up**, and a call leaves it when
it is hung up:

```text
CALLS
No calls up.
```

The dialpad stays in the horizontal centre of the page, and the window
size is left as it is.

### The dependency cost: nothing

No new crate.

### What is *not* in M4.9

* **The microphone is not fixed.** It is *measured* now: the app says
  what the level was, which devices were used, and whether the frames
  went out. If the machine's microphone is dead, the app says so — it
  cannot make it work.
* **The call page does not show the microphone's level during a call.**
  The meter is for the echo test; a live meter during a call is the
  same idea and is not built yet.
* **Two concurrent calls still open two sound cards** — see M4.5.

---

## M4.10 — The details are under the row they belong to

The report was:

> Thanks. Sound works. Calls shows only active. But now history details
> are missing.

with a picture of the history page in which the first row's button read
**"Hide"** — so the row *was* expanded — and the details were not on the
screen.

### What "missing" meant

The details were not missing. They were drawn **after the whole table**.

The history was an `egui::Grid`, and a grid sizes its columns by what is
in them. The details of a row are long — the full SIP URI, the exact
timestamps, the hangup cause — so they could not be a column of the
table: they would have made the table as wide as the longest URI. They
were therefore drawn below the table, and a history with twenty-five calls
put the details of the *first* row below the *twenty-fifth*, which is off
the screen.

So the button worked, the row was expanded, and the details were on the
page — just not on the part of the page anybody was looking at. Clicking
"Hide" and clicking "Details" looked like the same thing.

### The table is drawn by hand, and the details go under their own row

The C++ has the answer, and it is not a grid either
(`src/ui/HistoryPanel.qml`): the row is a `RowLayout`, and inside it there
is an **"Expanded details panel"** — a `ColumnLayout` with
`Layout.fillWidth: true` — that becomes visible when the row is
expanded. The details belong to the row and they are **inside** it.

So this build now does the same:

* the table is drawn by hand, with the cells placed at rects the code
  computes — not at rects egui sizes by their contents;
* the columns have **fixed widths** (`COL_DIR`, `COL_NUMBER`,
  `COL_ACCOUNT`, `COL_DURATION`, `COL_TIME`, `COL_CODE`, `COL_STATUS`), so
  a long URI cannot widen the table;
* the details are drawn **inside the row loop**, under the row they
  belong to.

The columns line up, which is the part a grid could not promise. Measured
at 1920 points wide:

| | dir | Number | Duration | Time | code | status |
|---|---|---|---|---|---|---|
| the header | 238 | **270** | 378 | 454 | 522 | 574 |
| the row | 238 | **270** | 378 | 454 | 522 | 574 |

The number in the row is at 270, exactly under the "Number" header — not
at 259, which is where the content-sized cell put it before.

(That measurement is of M4.10's table. [M6.15](#m615--the-history-says-which-account-the-call-was-on)
put an **Account** column between "Number" and "Duration".)

### The second bug: the table was wider than the window

Drawing the page is how the first bug was found, and it found another
one. The table was sized against `ui.available_width()`, and inside a
scroll area that number **runs past the edge of the window** — the
panel's own margin is not clipped away:

```text
the scroll area's content rect   [238.0 163.0] - [732.0 916.0]   (494 points wide)
the visible part of it            [230.0 163.0] - [716.0 916.0]   (478 points wide)
```

Sixteen points of the table were outside the window. In a 716-point
window the **"Details" button was past the edge** — the button that opens
the details could not be clicked at all, in a window the size the user
has.

The table is now measured against the **clip** rectangle, which is where
the window ends:

```text
the "Details" button ends at      707.6
the window is                     716.0
```

and when the page is too narrow for the fixed widths, the columns shrink
together, each by the same share, so they keep their proportions and
still line up.

### The dependency cost: nothing

No new crate.

### What is *not* in M4.10

* **The history is not paginated.** It draws every row it has, in a
  scroll area. A history of ten thousand calls is still ten thousand
  rows.
* **The details are not a copyable field.** The URI and the timestamps
  are labels; there is no button that puts them on the clipboard.
* **The columns cannot be re-ordered or resized.** The widths are
  constants in the code.

---

## M4.11 — Where the silence is

The report was:

> Hello, Thanks. No sound
> `INFO qsoftphone_media::audio: the device reported a buffer overrun; the
> audio carries on device="microphone"`
> echo test working fine. I hear myself.

Two things in it: no sound on a call, and a log line about an overrun. The
second one is a red herring — it is the **microphone**, it has been `INFO`
since M4.9, and the audio carries on. The first one is the report.

"No sound" is not a diagnosis. A call has two directions and three places
a thing can go wrong between the microphone and the ear, and each of them
looks exactly the same from the user's chair.

### What was measured, on the user's own PBX

Everything below was measured against the real Asterisk, on the user's
own account, with the user's own devices. The build's media path was
read end to end first — the codec framing, the negotiation order, the
jitter buffer, the resampler, the gain — and **nothing was wrong with
it**. The audio does reach the sound card.

The peer's RTP payload was then decoded and looked at, and that is where
the answer was:

```text
the first ~400 ms      -23 dBFS RMS, -18.5 dBFS peak
the rest of the call   -45 … -66 dBFS
the live level, once a second     -57 … -81 dBFS
```

There **is** audio on the line, and there is almost none of it: a burst
in the first second and then a signal that is barely above the noise
floor. The line is quiet, and the decoder was right to decode it.

Our own side, in the same call:

```text
the peer's audio, at the speaker      0.1469   (-16.7 dBFS)
the microphone picked up               0.0020 … 0.0123   (-54 … -38 dBFS)
```

The first number is exactly the peer's peak (0.1836) times the speaker
gain (0.8) — the audio arrives at the sound card at the level it should.
The second is a room with nobody in it: the measurement was taken with
no one at the machine.

### The app now says where the silence is

The call row carries a **live meter** for the peer, **three numbers** and
**one sentence**:

```text
Peer [▓░░░░░░░░░░░░░░░░░░] -60 dB   peaks: peer -15 dB · you -66 dB · speaker -17 dB
The peer is sending, but it is too quiet to hear — their microphone is muted, too far away, or turned down.
```

* the **bar** is the level *now* — the peer as they are at this moment;
* the **number** beside it is the same thing in decibels;
* the **peaks** are where each of the three got to during the call — what
  the peer sent, what the microphone picked up, and what the speaker was
  given;
* the **sentence** names the place the silence is in, in words.

The sentences are the ones that can be true:

| | |
|---|---|
| The microphone is muted | the peer hears silence |
| The speaker is muted | nothing comes out of it |
| The peer is sending silence | there is nothing on the line to hear |
| The peer is sending, but it is too quiet to hear | their microphone is muted, too far away, or turned down |
| The peer is sending audio, but the speaker is getting silence | the sound card is not playing it |
| The audio reached the speaker, but it is too quiet to hear | turn the speaker volume up |
| The peer hears nothing | nothing is leaving this machine |
| The microphone is picking up almost nothing | turn the microphone volume up, or the peer will hear silence |

**The peer is judged on the level now, and not on the peak.** A line that
carried a beep in the first second and room noise ever since is quiet,
and the peak would say the opposite — the peak was -15 dB in the call
above, and there was nothing to hear.

### The bug the picture found

The first picture of the new row showed the numbers **on top of each
other**: "peer -66 dB" printed over "-66 dB", both unreadable.

It was not the font and not the separator. The level meter painted its
own number in decibels **outside the space the layout had given it** —
the bar was allocated 140 points, the number was painted at 148 — so the
number landed on whatever came next, which was the text with the three
levels in it. Two pieces of text on top of each other are two unreadable
pieces of text.

The number is now **measured and given room in the layout**
(`layout_no_wrap` → the galley's width → the space the widget takes), so
it can never land on its neighbour. The test
`the_meters_number_does_not_land_on_the_next_thing` reads the two boxes
out of the frame and compares them, and it fails if the number is put
back where it was:

```text
the number              198.2 … 232.4
the text after it       198.2 … 287.6      <- the same x: on top of it
```

### The `--call` diagnostic

A call without a window, for when there is nobody at the machine to
listen to it:

```powershell
cargo run -p qsoftphone-app -- --call 559 --seconds 15
cargo run -p qsoftphone-app -- --call 559 --seconds 15 --codec PCMA
```

It registers, calls, and writes the levels of the call once a second and
the numbers of the media when it stops:

```text
the media of the call: codec=G722 pt=9 port=61123 remote=Some("193.178.169.164:50056")
                         mic=Some("Microphone Array (AMD Audio Device)")
                         speaker=Some("Headphone (Realtek(R) Audio)") problem=None
the levels of the call: peer=0.00119 peer_peak=0.18365 you=0.00026 speaker=0.14692
the call's media stopped received=504 sent=663 sent_silence=0 concealed=312
                          underruns=16194 incoming_peak=0.2296 outgoing_peak=0.0123
                          played_peak=0.1837
```

`--codec` forces the codec, which is how a call is checked against one
PBX codec at a time.

### The dependency cost: nothing

No new crate.

### What is *not* in M4.11

* **The sentence is not a diagnosis of the far end.** It can say that the
  peer's audio is too quiet to hear; it cannot say whether their
  microphone is muted, far away, or turned down. The user knows which
  it is.
* **The levels are not per-codec.** A G.722 call and a G.711 call are
  measured the same way, and the decibel figures are comparable because
  both are full-scale floats.
* **The peaks are never reset.** They are the peaks of the call, and a
  call that had one loud moment keeps that number until it ends.
* **The meter shows one direction.** The peer's level is the one that is
  a bar; the microphone and the speaker are numbers only.

---

## M4.12 — The codec the peer chose, and the frames that never came

### What the user reported

> Red is sent blue returning from rcho test. It's really weird. For test I
> use microsip with the same server - nice loud returning from asterisk
> echo. No issues at all.

MicroSIP, the same PBX, the same machine, the same extension: a loud,
clean echo. This app: the echo comes back, and it is broken.

### What was measured, on the user's own PBX

Everything below is a measurement. The `--call` diagnostic (M4.11) is
what made them possible: it places a call, runs for a given number of
seconds, and prints the numbers.

**Our sending is textbook-correct.** A dump of every packet that went
out, over twenty seconds: fifty frames a second, the sequence number up
by one every time, the timestamp up by 160, a hundred and sixty byte
payload, **zero** sequence gaps.

**The path carries what we send.** A 1 kHz tone injected where the
microphone's samples go in comes back out of the speaker at the same
level — correlation 0.999 — so nothing in the app is attenuating the
audio.

**And yet a quarter of the peer's frames never arrive.** Over a
twenty-second call: 1050 frames sent, 829 received, 206 lost. The
peer's own stream has holes in it — the sequence numbers jump by two
and by three — so the frames are gone before they reach us.

**It is not our receiving thread.** It spends 97 % of its time blocked
in the socket read, waiting for packets that do not come.

**It is not the codec.** A PCMA call loses the same 20–29 %.

**It is not the marker bit.** RFC 3551 §5.1 reserves it for the first
packet of a talkspurt and the packetizer sets it on every frame, which
is wrong — but clearing it changes nothing: 74 % either way.

**It is not our send timing.** A sender paced by a timer instead of by
the sound card, with a completely different shape of gaps, loses the
same.

### The bug: the peer chose the codec

`parse_answer` took **the first format in the peer's answer** that this
build speaks. Asterisk answers `m=audio 50026 RTP/AVP 9 8 0` — G.722
first — whatever the offer said, so every call landed on G.722, and the
user's own preference (`PCMA` first) was never consulted.

That matters because **G.722 is a stateful codec**. It is ADPCM, and it
keeps a state: the decoder at the other end has to see every frame, in
order, from the first one. A frame the network loses does not leave a
hole in the audio — it leaves the decoder out of step, and **everything
after it is noise** for the rest of the call.

G.711 does not have that problem. It is a lookup table: a lost frame is
a lost frame, and the next one is fine.

So the same 20 % of frames that the path drops costs a G.711 call a
dropout every half second, and costs a G.722 call a ruined conversation.
**MicroSIP asks for G.711 and gets a loud, clean echo; this app was
being pushed onto G.722 and was getting noise.**

The fix is one loop: the codec we use is the one **we** prefer among the
answer's formats.

```rust
for wanted in codecs {
    for format in &media.formats {
        ...
        if codec != *wanted { continue; }
        return Some(Answer { codec, ... });
    }
}
```

RFC 3264 §5.1 says the offer lists the formats in order of preference
and §6.1 asks the answerer to keep that order — but a peer that does
not keep it must not take the choice away from us. pjsip does the same
thing, and so does the C++: its comment says it, "the codec priority is
the single mechanism pjsip uses to decide which codec to put first in
the SDP offer/answer".

**The call now negotiates PCMA against the user's own Asterisk**, and
the echo comes back at the level we sent it.

### The bursts, and the jitter buffer

The peer's packets do not arrive one at a time every 20 ms. They arrive
in **clumps** — the median gap between two arriving packets is under a
millisecond — with gaps of up to half a second in between.

The jitter buffer held **five** frames. A clump of ten overflows it, and
the overflow drops the oldest frames *on our side*: they have to be
concealed, and a concealment is a hole in the audio that no amount of
decoding fills in.

It holds **twelve** frames now, which is enough for a clump, and the
number of concealed frames fell from 435 to 233 — the frames that are
genuinely missing, and no more. The *playout* delay went from 80 ms to
120 ms, which is the delay of the call; the holding area for a clump is
a different thing, and it costs nothing.

### The frames that never came are now counted

The holes in the peer's sequence numbers are counted, and they are told
apart from the frames we hid ourselves. The call row says so:

> The path is dropping the audio: 206 of the peer's 1035 frames never
> arrived (20 %).

And with G.722 it adds why that is worse than it sounds:

> G.722 keeps a state, so every lost frame leaves the peer's decoder
> out of step — G.711 would only drop out.

A quiet peer and a path that drops the audio sound the same to the ear.
Now they do not look the same on the screen.

### The clock, when there is no microphone

A call with no microphone has to send anyway: the RTP clock is what
tells the peer the call is alive. The sender made the silence itself,
on the frame clock — and it ran at **31 frames a second instead of 50**.

Windows' timers are coarse: a twenty millisecond wait can take
thirty-one. The sender waited twenty milliseconds between the frames,
so the RTP clock ran at half speed, and the peer heard our voice
stretched and full of holes.

The frames are now sent when they are **due**, and a frame that is
overdue is sent at once, so the clock stays in step with the wall clock
even though the waits are coarse. Measured: fifty frames a second.

### The dependency cost: nothing

No new crate.

### What is *not* in M4.12

* **The lost frames are not repaired.** They are gone, and no amount of
  buffering brings them back. The app says how many there were.
* **The peer's codec is still the peer's business.** We ask for G.711
  first and use it when the answer allows it; a PBX that answers with
  G.722 only gets G.722.
* **The diagnosis does not blame the network.** It says the frames did
  not arrive; whether the path dropped them or the PBX never sent them
  is not something this side of the call can tell.
* **The microphone is still not fixed by this.** A silent microphone is
  still a silent microphone — the call row says so in its own words.

---

## M4.13 — The two captures, side by side

### What the user asked for

> Hello. Please compare two dumps. 1st call qsoftphone - 2nd call microsip

One capture, two calls, one PBX: this app first, MicroSIP second. It is
1839 packets long and it holds four RTP streams — what each end sent,
and what each end got back.

### What is in the capture

| | **qsoftphone** | **MicroSIP** |
|---|---|---|
| Stream | `192.168.0.71:60712 ↔ 193.178.169.164:50196` | `192.168.0.71:38000 ↔ 193.178.169.164:50138` |
| What was sent | **PCMA (PT 8)**, 540 packets of 172 bytes | **G.722 (PT 9)**, 373 packets |
| The clock | 50.1 fps, timestamp +160 every time | 50 fps |
| Sequence gaps | **0** | **0** |
| **Marker bit** | **set on 540 of 540** | **set on 1 of 373** |
| Inter-arrival | p10 12.1 ms, p50 20.8 ms, p90 22.5 ms, max 23.6 ms | p10 19.7 ms, p50 20.0 ms, p90 20.3 ms, max 29.7 ms |
| What the PBX sent back | PT 8 for 525 packets, **PT 9 for the first 3** | PT 9 for all 374 packets |
| Sequence gaps (back) | **0** | **0** |

Two calls, one PBX, and **not one frame lost in either direction**. The
"a fifth of the peer's frames never arrive" of M4.12 was the environment
on the day, not the codec and not this app: the same build with the
same codec was clean at 19:43 on 2 November and broken from 20:17 that
evening, and it is clean today, with both codecs.

### The audio, decoded

Both calls were decoded with this crate's own decoders — the same G.711
and G.722 code that plays the audio:

| | sent (peak / rms) | returned (peak / rms) |
|---|---|---|
| qsoftphone | 0.1914 / 0.0144 | 0.1914 / 0.0264 |
| MicroSIP | 1.0000 / 0.0909 | 1.0000 / 0.0950 |

MicroSIP's echo is a copy: what came back is four per cent above what
was sent. Ours is the same at the peak, and the extra in the average is
the PBX's own **start beep** — a loud quarter of a second at the head of
the returned stream, louder than the speech, and part of what looked
"weird".

The app's own counters for that same call agree: `received=524 sent=540
lost=1 concealed=1 underruns=0`, with `incoming_peak=0.19140625` against
`outgoing_peak=0.19102521`.

### The answer is not the answer

The capture carries the SDP of both calls. Ours:

```
m=audio 60712 RTP/AVP 8 9 0
```

Asterisk's:

```
m=audio 50196 RTP/AVP 9 8 0
```

**G.722 first.** And yet Asterisk sent **PCMA** for 525 of its 528
packets. The answer is the peer's list of what it can do; the channel
codec is picked from the **offer's** order. That is M4.12's fix,
confirmed on the wire: this app asks for PCMA first and gets PCMA.

### The one difference: the marker bit

Everything else about the two streams is the same. This is not:

* ours: the marker is set on **every** packet — 540 out of 540;
* MicroSIP's: the marker is set on **one** packet out of 373.

RFC 3551 §5.1: the marker "is set to 1 to indicate that the packet
contains the first octet of a talkspurt". It marks where a talk
**starts** — not where every frame starts.

`rtc`'s packetizer cannot know that. It sets the marker on the **last**
payload of a frame, and a frame here is one packet long, so the marker
lands on every packet. pjsip — the media stack of the C++ reference —
does it differently and simply: it keeps a flag for "we are streaming",
clears it when nothing is transmitted, and sets the marker on the first
packet after that.

### The fix

The marker is now set by the RTP layer, which is where a talkspurt is
known:

* the **first** packet of the stream carries it — it is the start of the
  first talkspurt, and the peer may be waiting for it;
* the **first packet after a silence** carries it — that is where the
  next talk starts;
* **no other packet does.**

Silence is decided on the **samples**, before they are encoded, and it
travels with the frame into the sender (`OutboundFrame`). It cannot be
decided on the encoded frame: G.722 has no silence code at all, and
G.711's silence code is not the same thing as a quiet room. The
threshold is −54 dBFS — quiet enough for the hum of a room, loud enough
for a breath.

The tests read the marker bit off the wire (the top bit of the second
byte of the RTP header) and check all three cases: the first packet of a
stream, the first packet after a pause, and a stream that is silence
from beginning to end.

### The dependency cost: nothing

No new crate.

### What is *not* in M4.13

* **The frames the peer never sent are still gone.** M4.12 counts them
  and says so; nothing brings them back.
* **The send jitter is still ours.** Our inter-arrival spread is ±5 ms
  and MicroSIP's is ±0.3 ms: our clock is the sound card's 512-sample
  buffer against a 960-sample frame. A deadline-paced sender would
  narrow it, and that is a bigger change than this milestone.
* **The capture is not re-taken.** The marker bit is proved by the tests
  and by MicroSIP's stream in the same capture; a fresh capture of this
  app's own stream would be the confirmation, and it needs a capture
  tool on the machine.

---

## M4.14 — The echo test comes back

### What the user reported

> Some major bug with echo test in settings. After call with media —
> echo test stopped working.

The echo test is the microphone played back through the speaker: speak,
and hear yourself. It is the only test of the sound card that a user
can do alone, and after a call it stopped working — for the rest of
the session.

### The bug

The test refused to start when the sound card was busy:

```rust
if self.active_call().is_some() {
    self.echo_test = EchoTest::Failed("a call is up — the sound card is in use.".to_string());
    return;
}
```

`active_call()` is the call **the panel is showing** — the one the user
selected. It is set when a call is placed, and it is never cleared: the
call page keeps showing the call that is over, which is right. So after
the first call of the session `active_call()` was `Some(...)` for ever,
and the echo test refused for ever.

The sound card was free the whole time. The media is released *before*
the call-ended event is published — `session.forget_media(&call_id)`
runs first, and it closes the microphone and the speaker — so by the
time the app knows the call is over, the card has been given back.

### The test that kept it alive

There was a test for this: `the_echo_test_will_not_run_during_a_call`.
It used `run_a_call(&bus, "call-1", true)` — a helper that publishes a
call that starts, is answered **and ends**. The test asserted that the
echo test is refused while a call is up, and the call it built was not
up any more. It asserted the bug, and the bug survived every change
since.

The helpers now say what they mean: `run_a_call_that_stays_up` for a
call that is still there, `run_a_call` for one that is over.

### The fix

One predicate, and it asks the right question:

```rust
fn sound_card_is_busy(&self) -> bool {
    self.call_views.values().any(|view| !view.ended)
}
```

A call that has **ended** does not hold the sound card.

The test that catches it was written against the old behaviour and
failed with it: *"the sound card is still busy after the call ended"*.

### The other button

The **test sound** — the tone the settings page plays through the
speaker — had no rule at all, so it played **over a call**: a second
client on one endpoint, which is exactly what makes cpal report an
overrun and the audio break up. It now waits for the same reason.

### The dependency cost: nothing

No new crate.

### What is *not* in M4.14

* **The microphone gain is still not applied.** The config's
  `microphoneVolume` is stored and never used, so the microphone is
  played at unity whatever the setting says. That is the next
  milestone.
* **The echo test does not cancel the echo.** It is a loopback: the
  microphone is played back through the speaker, and what the
  microphone hears of the speaker is in the recording. Turning the
  volume down is the answer; cancelling it is not built.

---

## M4.15 — The volume controls, and the preamp

### What was asked for

> Can we add volume control to output and input (optional some kind of
> preamp)

And the finding that came with it: the microphone gain was **stored and
never used**.

### The knob that did nothing

The config has carried `microphoneVolume` since the beginning, and so
has the media state: `AudioState::mic_gain`, set from
`MediaConfig::microphone_gain`, read by **nobody**. The capture path
took the samples as they came and encoded them. The speaker's gain was
applied; the microphone's was not, so the setting was a number in a
file that changed nothing.

The C++ reference has the same gap — `microphone_volume` is written to
its config file and read by nobody there either. What the C++ *does*
have is a **live in-call volume slider** on the dialer's action bar
(`VolumeController`: a process-wide factor applied in the playback
callback), and that is what this build was missing.

So the input volume is applied now, and both directions have a knob.

### The preamp

A gain is a multiplier. Below 1.0 it turns the microphone down; above
1.0 it is a **preamp** — the microphone turned up, which is what a
quiet microphone needs.

The knob is in **decibels**: 0 dB is no change at all, and the scale is
the one every mixing desk and every telephone uses. A gain on its own
("×1.8") means nothing to a user. (The C++ maps its slider with x²
instead, which is a rough approximation of the same idea; decibels are
the scale itself, and they go both ways.)

| | the range | why |
|---|---|---|
| Microphone | −40 dB … **+24 dB** | a preamp: the voice louder than the room |
| Speaker | −40 dB … **+12 dB** | a headphone on a quiet machine is quiet |

The gain is applied to the **samples**, before they are encoded — where
a level is a level. G.722 has no silence code and G.711's silence code
is not the same thing as a quiet room; the same is true of a gain.

### Where the knobs are

* **The call page**: the two knobs, next to the mute buttons, where
  the C++ has its slider. They change the call that is up.
* **The settings page**: the volume every call *starts* with — and it
  takes effect at once on the call that is up, because a volume that
  has to be set again for every call is a volume nobody sets.

The settings are written to the file when the drag **ends**, not on
every step of it: the file is written on the thread that draws the
window, and a drag that writes a file sixty times a second is a drag
that stutters.

### Two numbers, not one

The microphone's own level and what we send are two numbers now:

* `outgoing_peak` — what the microphone picked up. It answers "did the
  microphone hear anything at all".
* `sent_peak` — what leaves the machine, after the gain. It answers
  "what does the peer hear".

The difference between them is the preamp, and the diagnosis asks the
right one for each question: *"The peer hears nothing: nothing is
leaving this machine"* is about the sent level, and *"The microphone is
picking up almost nothing — turn the microphone volume up"* is about
the microphone's own.

### The dependency cost: nothing

No new crate. egui has the slider, and the media crate already had the
gain — it was only never applied.

### What is *not* in M4.15

* **The ringtone and the ringback have no knob.** Their volumes are in
  the config and are not applied either.
* **The preamp turns the room up with the voice.** It is a gain, not a
  filter: it cannot separate a quiet voice from a quiet room.
* **The call page's knobs are not remembered.** The next call starts
  at the setting in the settings page.

---

## M4.16 — The call is said once

### What the log showed

The user's own log, read to see whether the sound card was free after
a call, said this:

```text
the call's media stopped received=199 sent=212 ... lost=0 underruns=0
the call's media stopped received=199 sent=212 ... lost=0 underruns=0
```

The same call, twice.

### Why

The media says what the call did when it **stops**, and the session is
**dropped** right after it stops — and the drop says it again, because
the drop is the safety net for a session that was never stopped (the
account is unregistered in the middle of a call, and the numbers still
have to be said).

Both were right on their own and wrong together: `stop()` always runs
before the drop, so every call was written twice.

### The fix

One flag on the session: the first of the two to speak says it, and
the other is silent. The safety net is still there — a session that
was never stopped still says its numbers when it goes.

The test reads the log the way the other logging test in this
repository does — a subscriber that keeps what it is given — and counts
the lines.

### The dependency cost: nothing

No new package. `tracing-subscriber` was already in the tree (the core
and the sip crate use it); naming it as a **dev**-dependency of the
media crate adds nothing to the build.

### What is *not* in M4.16

* **The log is not a report.** It is what the media saw, and it is
  said once, at the end. A call that is still up says nothing about
  itself until it is over.

---

## M5 — Transfer

### What happens

A transfer is a `REFER` (RFC 3515): the peer we are talking to is asked
to put a new leg up. There are two flavours, and they differ only in the
`Refer-To`:

```text
Blind:
  Refer-To: <sip:bob@target.example.com>

Attended (RFC 5589) — the `Replaces` names the dialog by all three of
its identifiers, so the peer can find it:
  Refer-To: <sip:bob@target.example.com;method=INVITE?Replaces=1a2b3c%40192.0.2.4%3Bto-tag%3Dpeer-tag%3Bfrom-tag%3Dour-tag>
```

The peer answers `202 Accepted` and then reports the progress of the new
leg over a `NOTIFY` (RFC 3515 §3.4). The progress arrives as a
`call_transfer_progress` event, and the call page says what is
happening.

There is a **third** method, and it is the one a hardware SIP phone
uses: the **PBX feature code**. The app types `*2<target>#` as DTMF and
the *server* does the transfer. It needs no `REFER`, no consultation and
nothing for the far side to match, so it works on a PBX that does not
honour a `REFER` at all — and it is the C++'s own third method.

### The `NOTIFY` is read by hand

rsipstack has a `ReferStatus::parse` for exactly this — and it does not
work. It looks for the `Event` and `Subscription-State` headers among the
**unknown** ones, and rsipstack's own parser knows both of them, so it
never finds them and the parse always comes back empty.

`sip::transfer::refer_progress` reads the typed headers the stack
actually produces: the `Event: refer` that says it is a transfer, the
`message/sipfrag` body that carries the referred call's status line, and
the `Subscription-State` that says whether the subscription is still
alive and why it ended.

Two rules in it are worth stating:

* **The last status line in the body is the progress.** RFC 3515 §3.4.1
  allows the body to carry several; a body with `100 Trying` and then
  `200 OK` is reporting progress, and the progress is the 200.
* **The body decides, and the reason does not.** `terminated;reason=noresource`
  does **not** mean the peer could not route to the target — it means the
  subscription is over. RFC 3515 §2.4.7 asks for exactly that on the
  final NOTIFY of a **successful** transfer, and pjsip's own state name
  for a terminated subscription is the literal string
  `terminated;reason=noresource`, so a server says it on every transfer
  that ends. The rules are:

  | | |
  |---|---|
  | `200 OK` in the body | the transfer worked |
  | `4xx` or `5xx` in the body | it failed |
  | the subscription ended and the body said anything else | it failed |
  | the subscription is still alive | it is in flight |

  Reading `noresource` as "no route to the target" — as the C++'s own
  comment does — reports **every successful transfer** as a failure,
  because that is the string every successful transfer ends with.

### The `Replaces` names the dialog by all three of its identifiers

The attended transfer names the dialog it is handing over, so the peer
can bridge to it. A dialog is named by **three** things (RFC 3891 §3.1):
its Call-ID, the tag the peer put on its `To`, and the tag we put on our
`From`.

§5.6's example is the Call-ID alone — `call-id%40host` — and it is kept
in the core and tested, but it **cannot** match a local leg. Asterisk
looks the dialog up with all three:

```c
pjsip_ua_find_dialog(&replaces->call_id, &replaces->to_tag, &replaces->from_tag, PJ_TRUE)
```

(`res_pjsip_refer.c`, `refer_incoming_attended_request`). With only a
Call-ID the lookup fails, and Asterisk falls through to the
`external_replaces` dialplan path — which is the user's error, verbatim:

```text
Received REFER for remote session on channel 'PJSIP/104-0000003e' from endpoint '104'
but 'external_replaces' extension not found in context test
```

So what goes on the wire is the tagged form:

```text
Refer-To: <sip:bob@target.example.com;method=INVITE?Replaces=1a2b3c%40192.0.2.4%3Bto-tag%3Dpeer-tag%3Bfrom-tag%3Dour-tag>
```

The `;` and the `=` are percent-encoded because the value is parsed as a
`Replaces` **header** once the escapes are undone — and pjsip sends the
same string (`pjsua_call_xfer_replaces`). The two tags look swapped
against what they are called: the **to-tag** is the *peer's* tag (our
remote tag) and the **from-tag** is *ours* (our local tag), because the
two ends of a dialog hold the same two tags the other way round.

The host is the one the Call-ID carries, not the host of our contact: the
peer matches the whole Call-ID it received.

### The Contact has to be the **public** address

Every in-dialog request — the REFER, the BYE, the DTMF `INFO` — carries a
`Contact`, and it has to name the address the peer can actually reach us
at. Behind a NAT that is not the address of our own socket.

rsipstack builds the dialog's own Contact from the transport's address
when the dialog is created without one, and on a machine with more than
one network interface that is a gamble. The user's own PBX showed the
result: `<sip:10.251.7.193:5060>` — the **VPN interface's** address,
which the peer cannot reach at all.

It is not a cosmetic difference. **Asterisk sends the transfer's NOTIFYs
to the Contact of the REFER** (RFC 3515 §3.4), so with a private
Contact the progress never arrives: the app never learns that the
transfer worked, never releases the original leg, and **the call never
ends**. The user's two reports — *"the call does not end after the
transfer"* and *"it picks some other address, it's my VPN interface"* —
were the same bug.

The registrar says where it sees us from — RFC 3581's `received` and
`rport` in the `Via` of its answer — and that is the address the
Contact has to carry. The dialog is created with it now, so every
in-dialog request carries it.

### The `Refer-To` names the **target**, not the server

The attended transfer's `Refer-To` names the third party the
consultation was placed to: the number the user dialled.

The dialog's own snapshot carries the peer's **Contact**, and when the
consultation went through a PBX that Contact is the *server's* address.
A `Refer-To` that names the server is a transfer to the server. pjsip
does not have the problem — it takes the consult call's remote URI,
which is the third party's address.

It matters for the fallback: when the peer cannot match the `Replaces`
— it does not know the dialog — it dials the `Refer-To` instead
(Asterisk's `external_replaces` path). With the target in it, that
fallback is a sensible blind transfer; with the server's address in it,
it is a transfer to the server.

### The original leg goes when the transfer works

The brief is explicit: *"Tear down the original leg on success."* The
user is otherwise still connected to the old peer while the banner says
"Transferred".

The release belongs to the **call layer**, not to the interface: the
`NOTIFY` that reports the new leg as answered is what ends the original
call, and the interface only draws what it is told.

The C++ does not do this. `CallController::onTransferStatus` composes the
banner string and nothing else, and its own comment says why it can
leave it alone — *"200 OK — new target answered; the original call will
be torn down by Asterisk imminently"*. A PBX that tears it down is a
PBX that agrees; a PBX that does not is exactly the case the user is
left connected to the old peer. This build hangs the leg up itself.

For the attended transfer the **consultation leg goes with it**: it is
our own leg, and a leg left up holds the microphone for a call the user
has already left.

### A failed transfer keeps the call up

A transfer that fails — the target cannot be reached, the peer refuses
the `REFER` — leaves the original call alone. The user may want to try
again, and a call that no longer exists cannot be retried. This is the
choice the brief offers, and it is the one this crate makes.

### The banner is the C++'s wording

`CallController::onTransferStatus` composes one string, and it is
composed the same way here:

| | |
|---|---|
| 100 | "Transferring… new target trying" |
| 180, 183 | "Transferring… new target ringing" |
| 200 | "Transferring… new target answered" |
| 400…699 | "Transfer failed: `<code>` (`<reason>`)" — and the reason is left out when it is `noresource` |
| a failure that never got an answer | "Transfer failed: no route to target" |
| anything else | "Transfer ended (`<reason>`)", or "Transferring…" |

**One thing is not the C++'s: the progress decides, and `noresource` is
not shown.** The C++ reads `noresource` as *"the subscription ended
without a resource being created (Asterisk couldn't route to the
target)"* and puts it in the banner — so a failed transfer reads
"Transfer failed: 486 (noresource)", which explains nothing, because
`noresource` is on **every** terminating subscription.

The C++ checks the reason *last*, so its successes are right. M5 checked
it **first**, and every successful transfer was reported as "no route to
target". The banner now takes the **progress** and the **code**:

* the progress says whether it failed;
* the code says how far it got;
* the reason is shown only when it is not `noresource`.

### The interface

The **Transfer** control is on the call page, under the mute buttons —
the call the `REFER` goes out from. It opens a **popup**, the way the
C++ has it (`src/ui/Dialer.qml`, a `Popup` with `modal: true`).

It is a popup because the transfer is three steps and the button that
finishes it must not be somewhere the user can lose. The first attempt
put the controls inline on the call row, and it failed twice over: the
row sits at the bottom of the page, and the moment the consultation
dialled it became the active call — so the controls followed the
*active* call and vanished. The user was left with two calls on the
screen and no way to finish the transfer.

The popup has the C++'s two phases:

* **input** — "Transfer call to", a number, and **Blind transfer** or
  **Attended transfer**;
* **consult** — "Consulting — complete transfer", a sentence saying
  where the consultation is ("Dialing…", "Ringing the target…",
  "Consultation answered — speak to the target, then complete the
  transfer.", "Consultation ended."), and **Complete transfer** /
  **Cancel consultation**.

The **Complete transfer** button is always there — greyed out until the
target **rings**, with the sentence above saying why. A button that is
not there is a button the user cannot find; a button that is there and
greyed out, under a sentence that says why, is one they can. The C++
greys it out until the target **answers**; M6.5 changed that, and
[the reason](#m65--the-transfer-completed-while-the-target-is-still-ringing)
is in RFC 3891 §3.1.

Escape closes the popup, but not while a consultation is in flight:
closing it then would leave the consultation leg up with nobody able
to reach it. This is the C++'s rule (`closePolicy: Popup.NoAutoClose`
in consult mode).

While the consultation is up the original call's microphone is muted: the
peer must not hear the conversation with the third party. That is a
**local mute, not a SIP hold** — the peer is not told, and it has no way
of knowing a hold happened.

### The third method: the PBX feature code

The popup offers a third button, **PBX feature code**, and it is the one
a hardware SIP phone uses. The phone's transfer key sends the PBX's
code, the user dials the target, and the phone sends the terminator —
the PBX does the transfer and the phone only types.

That is `*2<target>#` on Asterisk (`*3` for the attended flavour), sent
as DTMF over `INFO`, one digit at a time with a pause between them,
because the server matches the code as a dialplan pattern and needs to
see the digits arrive as a sequence rather than as one burst.

The prefix is editable in the popup, because it is the **server's**
setting and not this build's: Asterisk's `*2` is a dialplan extension,
and what it does depends on the dialplan. The default is `*2` — the
blind transfer code.

This method needs no `REFER`, no consultation and no `Replaces` for the
far side to match, so it gets a transfer through a PBX that does not
honour a `REFER` at all — and the C++ has the same third method, for
the same reason.

What it cannot do is report progress: the app types the code and the
PBX takes the call from there. There is no `NOTIFY` to read, so the
banner has nothing to say about how the transfer is going.

It is also the one the brief calls out by name (§5.9): *"A PBX
feature-code transfer (`*2<target>#`) must send the whole string as raw
DTMF and must not be re-intercepted by the configured `*2` rule."* The
string is sent whole, and it is sent from the app's DTMF path rather
than from the dialpad — so the configurable `code → action` rules of
§5.9, when they land in M6, have to be careful about where they
intercept.

### The page does not jump

The user's second report: the transfer field jumped about when the
microphone level changed.

The cause was the **diagnosis** — the sentence under the meters that
says what is wrong with the audio ("The peer is sending silence…"). It
appears and disappears as the levels move, and a line that changes the
height of the page moves every button under it. The field the user was
typing into was one of the things that moved.

The diagnosis now has a space of its own that does not change size,
and the text is clipped to it — a sentence too long for its space says
the rest on hover. The rule is general: **a control must not move
while the user is using it**, and a live reading must never decide how
much room the page takes.

### The dependency cost: nothing

No new package.

### What is *not* in M5

* **A SIP hold is not implemented.** The original call is muted locally
  during an attended transfer, not put on hold with a re-INVITE. The
  peer sees a silent call, not a call on hold.
* **A transfer we are *given* is declined.** A peer that sends us a
  `REFER` gets `501 Not Implemented`: this build does not take part in a
  transfer it is handed, and saying so is the honest answer.
* **The `Replaces` on the wire is the tagged form.** §5.6's Call-ID-only
  form is still in the core and still tested, but it is not what goes
  out: a PBX that matches a dialog by its tags — which is what Asterisk
  does — cannot find a dialog by its Call-ID alone.
* **The feature code is the server's, not this build's.** The app types
  `*2<target>#` and the PBX does what `*2` does. If the dialplan has no
  `*2` in it, nothing happens, and nothing here can tell the user why.
* **The consultation is not bridged by us.** The peer bridges to it —
  that is what the `Replaces` means.

---

## M6 — The sounds the softphone makes for itself, and the call that is redirected

### What happens

Three things, asked for together:

1. **A call that comes in rings.** The softphone plays a ringtone of its
   own while the call is ringing — the C++'s `RingtonePlayer`. The ringtone
   is picked in the settings: a WAV file of the user's, or the built-in
   tone.
2. **A call we made rings back.** When the phone we called answers with a
   `180 Ringing` that carries no SDP, there is nothing to hear, so the
   softphone makes its own ringback — the C++'s `RingbackPlayer`.
3. **A call that is still ringing can be redirected.** The incoming-call
   screen has a **Redirect** button: it answers the `INVITE` with a `302
   Moved Temporarily` and a `Contact` naming the target. The call is never
   answered — this is forwarding without answering.

### The ringtone is generated, not shipped

The C++ ships `src/ui/assets/ringtone.wav`: 8 kHz mono 16-bit, six seconds
long, two seconds of tone and four of silence. This build **makes** that
sound instead of shipping it: 440 Hz and 480 Hz together, two seconds on and
four off, with a 20 ms fade at each end so it does not click.

That is a deliberate trade. A binary asset has to be built, copied next to
the executable and found at run time, and a softphone that cannot find its
ringtone file rings silently — the one failure a user cannot forgive. The
generated tone is the same shape of sound and it is always there.

A WAV file **is** honoured when the settings name one: `audio.ringtone_file`
is read as 16-bit PCM, mono or stereo (a stereo file is mixed down to
mono), and resampled to the device's own rate. A file that cannot be read
is not a reason to be silent: the built-in tone plays instead, and the log
says why.

### The ringback plays only when there is nothing to hear

The ringback is a single 440 Hz tone, a second in every four — the C++'s
`RingbackPlayer`, which synthesises it with pjmedia's tone generator rather
than reading a file.

It plays on **one** condition: the peer answered our `INVITE` with a `180
Ringing` (or `183 Session Progress`) that carried **no SDP**. That is the
ordinary ringback from a PBX, and there is no RTP in it — nothing is being
sent to the speaker, so the softphone makes the sound itself.

If the `180` **does** carry an SDP, the peer is already sending audio, and
the softphone keeps quiet: a ringback on top of the peer's own ringtone is
two rings at once. The fact travels on the event as `has_early_media` —
the SIP layer knows what the response carried, and the app, which owns the
sound, decides what to do about it.

> **Early media itself is not implemented.** The media still starts at the
> `200 OK`, so a `180` **with** an SDP gives silence until the call is
> answered. That is a separate piece of work, and the ringback does not
> pretend otherwise: it stays quiet exactly when there *is* media to come.

### The redirect is a `302`, and it is called "Redirect"

RFC 3261 §21.4's `302 Moved Temporarily` is the forwarding answer: the
caller is told to try somewhere else, and where is in the `Contact`.

The button is called **Redirect** and not **Transfer** on purpose. The call
page already has a button called *Transfer*, and it does something else
entirely — it sends a `REFER` and asks the peer to put a new leg up, with
the far end on hold until the new leg answers. Two buttons with the same
name and different meanings are a trap, and the names are also the
difference between "I am moving this call" and "I am not taking this call".

The `302` goes out through the **cloned transaction sender**, because
rsipstack's `InviteDialog::reject` cannot add a `Contact` — and a `302`
without a `Contact` is a `302` that says nothing. The response is built by
hand from the request (the `Via`, the `From`, the `To`, the `Call-ID` and
the `CSeq` are copied) and the `Contact` is pushed onto it.

The target is written the way the app writes every other number: `200`
becomes `sip:200@<the registrar>`, so the caller is sent to the same place
the app would have dialled.

### The sound is played on a thread of its own

`SoundPlayer` lives in the media crate. It opens the speaker itself, on a
thread of its own, and the interface never waits for it (§6): `play()`
returns at once, `stop()` sets a flag and does not join, and the *next*
play joins the previous thread on its own thread.

The C++ mixes the ringtone into the same conference bridge the call uses.
This build cannot: the media crate opens a **pair** of devices per call, and
a second stream on the same Windows device is the shared-mode case — it
works, and the two streams are mixed by the audio engine.

The sound belongs to a **call**: the ringtone stops when that call is
answered, and the ringback when it is. Another call ending does not silence
it.

### The 60-second watchdog

The C++'s two players both have it, and it is worth keeping: pjsip 2.14 has
a path where the call is torn down so fast that the disconnected state
never reaches the UI, and without the cap the tone would play for ever.
This build has no such path — but a call that rings for ever is still a
fault, so the player caps every sound at a minute.

### The settings are global, as they are in the C++

The ringtone file and the two volumes live in the `audio` section of the
config file, which is **app-level**. A per-account ringtone would need a
column on the account and a migration, and the C++ does not have one
either — so the first version is the one that matches the reference.

The defaults are the ones the C++ uses, except the inbound ringtone's
volume: `ringtone_volume` is **0.9** here and 0.7 there, and the backlog
said to align it when the player landed. The ringback is 0.7 in both.

### The settings page scrolls now

The settings page grew a section, and it was already close to the bottom of
the window: the echo test — the thing that answers "is my microphone
working?" — was falling off the bottom and could not be reached. The page
is now in a scroll area, and the ringtone section was made compact enough
that everything fits in the default window anyway.

### The dependency cost: nothing

No new package. The tones are made with `f32` maths, the WAV is read with
`std::fs`, and the player is `cpal` — which M4 already brought in.

### What is *not* in M6

* **Early media is not implemented.** The media starts at the `200 OK`, so a
  `180` with an SDP is silent until the call is answered.
* **The redirect is not a `SIP 302` with a `Reason` header**, and it does
  not follow the call after it: the app marks the call as redirected and
  stops watching it.
* **The sound is not mixed into the call.** It is a second stream on the
  same device, not the same conference bridge.
* **M6's other items are not started**: the accounts UI, the transport
  picker, the SIP domain and the outbound proxy. This milestone is the
  three things that were asked for; the rest of M6 is still M6.

---

## M6.2 — The ringtone per account, the call the panel shows, and the held leg

Three things, all reported after M6.1 went out.

### The ringtone is per account now

The user asked for it: *"I meant to play some audio to inbound call.
That the user can separate account with audio."* A softphone with two
accounts wants two rings — the ring is how you know **which** line is
calling you.

So the ringtone file is a column on the account (`ringtone_file`), with
a field in the account editor. The lookup is: **the account's own file
first**, then the app's own file (`audio.ringtoneFile` in the settings),
then the built-in tone. An account with nothing set rings exactly like
the app does.

The column was added after the first release, so it comes with the
migration that brings an older database up to it — `ALTER TABLE accounts
ADD COLUMN ringtone_file TEXT NOT NULL DEFAULT ''`. The default matters:
the accounts that are already there get an **empty** ringtone, not a
null one, and they survive the migration with their rows intact.

### The panel follows the call that is up

*"The user must click to the call to have active screen of the call"* and
*"dialpad input ignored in main screen"*.

They were the same bug. The panel showed **one** call, and the app never
let go of it: the active call was only set when there was **no** active
call, and it was never cleared when a call ended. So after the first call
of the day, the panel stayed on that dead call — and the keypad, which
sends its DTMF to the active call, thought the app was idle and dialled
a number instead of sending a tone.

Three rules now, and they are the C++'s in spirit — the C++ has a window
per call, so it never has this problem:

* **A call that has ended gives the panel up.** The panel moves to the
  newest call that is still up.
* **A call that is answered takes the panel.** It is the call the user is
  talking to, and the keypad has to send its tones there.
* **A call the user picked in the list keeps the panel**, until that call
  ends. The pick is theirs, and a call being answered somewhere else
  does not overrule it.

Hanging up a call in the list no longer takes the panel to it either:
the user did not ask to look at the call they are hanging up.

### The attended transfer holds the original leg

*"I can hear the called line and the ring tone in the same time. Normal
is calling leg went hold."*

The original leg was only **locally muted**: the microphone was muted,
so the peer could not hear the conversation with the third party — but
the speaker was not, so the user heard the other party **and** the
consultation's ringback at the same time.

Now the original leg goes on a **real hold**, as the C++ does
(`CallController::holdCall` before the consultation is dialled,
`unholdCall` when the transfer is called off):

* A hold is a **re-INVITE** whose SDP says `a=sendonly` (RFC 3264 §5):
  "I will send, I will not receive". The peer answers `a=recvonly` and
  stops sending, so the far end goes quiet.
* The re-offer names **the codec that was negotiated and nothing else**.
  A hold must not change the codec under the call.
* The speaker is muted **at once**, before the re-INVITE goes out: the
  peer takes a moment to stop, and a user who is on a consultation
  should not hear the other leg in the meantime. If the peer refuses
  the hold, the speaker comes back — a silent user with a live peer is
  worse than a loud one.
* When the transfer is called off, the original leg comes off hold and
  gets its microphone back.

The transfer popup says **"Original call on hold — the other party cannot
hear you"**, because a leg that goes quiet without saying why looks like
a fault.

### The dependency cost: nothing

No new package: a column, a migration, a re-INVITE that rsipstack
already knows how to send, and a flag that was already there.

### What is *not* in M6.2

* **There is no file picker.** The ringtone file is typed, as every
  other path in this app is.
* **The held leg is not unheld when the transfer completes.** The
  original leg is released then, so there is nothing to unhold.
* **The peer is not told that the call is on hold in words.** It is
  told in the SDP, which is how a hold is told.

---

## M6.3 — The consultation that dies

*"Case atd transfer with refer — if transferee dest does cancel the call with
cancel or other error code, complete transfer and cancel consultation still
presented. If user hit complete transfer that hanging up the call."*

### What the log showed

The user's own log (`qsoftphone.log.2026-11-09`, 21:25) has the whole
story in eleven lines:

```
21:25:39.683  INVITE sip:105@193.178.169.164:5161   <- the consultation
21:25:39.935  200 OK                                 <- the target answered
21:25:43.191  REFER sip:asterisk@193.178.169.164:5161   <- "Complete transfer"
21:25:43.442  202 Accepted
21:25:43.444  NOTIFY  Subscription-State: active
21:25:43.444  NOTIFY  Subscription-State: terminated;reason=noresource
21:25:43.446  BYE  (the consultation)
21:25:43.447  BYE  (the original call)               <- ours
```

Three things were wrong, and one more turned up on the way.

### The popup did not follow the consultation

The transferee destination can end the consultation itself: it hangs up,
it cancels, or the call fails with an error code. The app noticed none of
it — the transfer popup went on offering **"Complete transfer"** and
**"Cancel consultation"** for a call that was already gone.

The popup now **follows the consultation**. When the consultation ends:

* the popup closes,
* the original leg comes **off hold** — the hold was ours, put there
  for the consultation, and the user is talking to that peer again,
* the status line says **"The consultation ended — the transfer was
  called off"**.

That is the C++'s rule, in `Dialer.qml`: the popup polls the
consultation call's state every tick, and when that call dies it calls
`_cleanupConsult()` — unhold the source, clear the consult state, close
the popup — and the transfer-status banner takes over for the user.

The popup also refuses to offer the buttons for a consultation that is
over. A button that cannot work is a button that must not be there:
pressing it would send a REFER for a call that is gone, and §5.6 takes
the original leg down with it.

### "Complete transfer" on a dead consultation hung the call up

The REFER for a consultation that is over is a transfer that cannot
work. The peer answers it with a failure, and §5.6 releases the original
leg when the NOTIFY reports the transfer as done — so the user lost the
call they were in.

Two guards now:

* the **button** is only there for a consultation that is alive and
  answered, and
* the **action** refuses a consultation that is not up:
  *"The consultation is over — there is nothing to transfer."* Nothing
  goes on the wire.

### A transfer that failed puts the original call back on the line

The policy in this README already says that a failed transfer keeps the
original call up, so the user can retry. But the leg was still **on
hold** — the hold belonged to the consultation, and the consultation is
over. The hold comes off now, and the microphone comes back with it.

### The `Replaces` was in the wrong place

The log's `noresource` is the server saying **"no route to target"**:
it could not find the consultation dialog, so it treated the transfer as
one to another machine.

The dialog was named as a **URI parameter** inside the `Refer-To`:

```
Refer-To: <sip:105@193.178.169.164:5161;method=INVITE?Replaces=5ed9369c...>
```

That is the form RFC 3515 §2.1 shows — and the form a server that
reads the URI parameter finds. Asterisk reads the **`Replaces` header**
(`ast_sip_get_replaces()`) and does not look at the URI at all, so it
never saw the dialog. The C++ reference is pjsip's `Call::xferReplaces`,
which builds a **header**.

So the header goes out as well, with the same three identifiers and
unescaped (a header is not a URI parameter):

```
Replaces: 5ed9369c7ccc4c29913befe04e089e74@restsend.com;to-tag=35583397-...;from-tag=CLDOGrFp>
```

Both forms name the same dialog, so a server that reads either one
finds it.

### The dependency cost: nothing

No new package: a header that rsipstack already knows how to carry as
an unknown header, a flag on the transfer state, and the rules that were
already in the C++.

### What is *not* in M6.3

* **The CANCEL is not answered.** rsipstack 0.7.9 drops an incoming
  CANCEL for a call that is not up yet — the client transaction is not
  confirmed, and the stack only replies to a CANCEL on a confirmed
  server dialog. The `487` that follows it is what ends the call, and
  the app hears that; answering the CANCEL would need a patch to the
  stack.
* **The consultation is not dialled again after a failure.** The user
  presses "Complete transfer" again, or calls the target themselves.
* **A blind transfer is not affected.** There is no consultation and no
  hold in that case, so there is nothing to take back.

---

## M6.4 — The file the user picks

*"Ok. Looks nice. Let's add some interface to obtain ringtone audio
files like browse."*

### What the C++ has

`src/ui/SettingsWindow.qml` has, next to the ringtone field, a
**"Browse…"** button and a **"Reset"** button, and a QML `FileDialog`:

```qml
FileDialog {
    id: fileDialog
    title: qsTr("Pick a ringtone WAV file")
    nameFilters: [ qsTr("WAV files (*.wav)"), qsTr("All files (*.*)") ]
    fileMode: FileDialog.OpenFile
}
```

Until now the ringtone file could only be **typed** into a field, and a
path that is typed wrong is a path that does not ring. The C++ lets
the user *pick* the file, and that is what is missing here.

### What there is now

**Browse…** and **Reset**, on both places a ringtone file lives:

| Where | The file | Browse… | Reset |
|---|---|---|---|
| The settings page | the app's own ringtone | yes | yes — back to the built-in tone |
| The account editor | one account's ringtone | yes | yes — back to the app's ringtone |

The dialog is the operating system's own window, with the C++'s title
(*"Pick a ringtone WAV file"*) and its two filters — **WAV files**
(`*.wav`) and **All files** (`*.*`), so a ringtone that is called
something else can still be picked.

### The dialog is on a thread of its own

A file dialog stays open until the user has answered it. Opening it
on the interface thread would freeze the window for as long as the
user takes to look at it, so the dialog is opened on a **worker
thread** and what it says arrives on a channel, which the app drains
at the top of the frame — the same pattern as the registration state,
the call events and the media (§3: the interface never waits).

That is not a workaround around `rfd`; it is what `rfd` does itself
for its own asynchronous API, and on Windows it has to be that way:
the COM apartment the dialog lives in is per **thread**, and `rfd`
initialises COM (`CoInitializeEx(COINIT_APARTMENTTHREADED)`) on
whichever thread opens the dialog.

The window keeps running while the dialog is up. The **Browse…**
button is greyed out until the dialog has been answered, so there is
never more than one of them.

### A picked file has to be a file the softphone can play

The "All files" filter is an escape hatch, and it lets the user pick
something that is not a ringtone at all. The file is therefore read
**before** it is accepted, with the same reader the ringtone itself
uses (`qsoftphone_media::read_wav` — 16-bit PCM, mono or stereo, and
a stereo file is mixed down to mono). A file that cannot be played is
refused, and the status line says why:

> That file cannot be used as a ringtone: C:\sounds\notes.txt is not
> a WAV file

The check is on the worker thread, with the reading, so a big file
does not stall the window. The point is that the ringtone setting can
never become a file that will not ring: the built-in tone is the
fallback, and a ringtone that silently does not ring is the one
failure a user cannot forgive.

### An account's ringtone is an editor field

A picked file for the **app's** ringtone is written to the settings
file at once. A picked file for an **account's** ringtone goes into the
editor, like every other field of it — the account is saved when the
user presses "Save", and the status line says so:

> Picked C:\sounds\office.wav. Save the account to keep it.

The dialog is modal to the *user*, not to the app: the window keeps
running while it is up, and the user can pick another account behind
it. So the answer carries **which account** it was for, and a file
that comes back for an account the user has since left is refused:

> The account changed while the dialog was open — pick the file again.

### The dependency cost: one package

`rfd` — the operating system's own file dialog. **One** package name
on each target (Windows 309 → 310, Linux 389 → 390), two lock
entries. The full accounting, and why it is 0.17 and not 0.18, are in
[the dependency budget](#the-dependency-budget) above.

### What is *not* in M6.4

* **The dialog is not parented to the app's window.** `eframe` keeps
  the raw window handle private (`raw_window_handle` is `pub(crate)`
  in `epi.rs`), so there is no handle to give `rfd`. The dialog is a
  window of its own: it comes to the front, because a process that
  owns the foreground may always bring its own windows forward, but it
  is not modal to the app's window — the app keeps running.
* **macOS has no "All files" filter.** The macOS panel merges every
  filter into one flat list of allowed types, and there a `*` is not a
  wildcard but a literal extension. The WAV filter stands on its own
  there.
* **The Linux and macOS builds are unverified from here.** This
  machine is Windows: the portal backend on Linux and `NSOpenPanel` on
  macOS are the upstream code paths, but they have not been run.
* **The dialog does not remember the last folder.** It opens in the
  folder the current ringtone is in, and in the system's own default
  place otherwise.

---

## M6.5 — The transfer completed while the target is still ringing

*"Can we add the user option to complete atd transfer with refer before
answer. User hears ringtone and complete transfer giving completion on pbx
logic."*

### What the C++ does

The C++ offers **Complete transfer** only once the consultation has
**answered**. `src/ui/Dialer.qml` puts the condition in the button's
`enabled`:

```qml
enabled: transferPopup._inConsultMode
    ? (transferPopup._consultState === "answered"
       && transferPopup._sourceCallId > 0)
    : (transferField.text.trim().length > 0
       && root._callId > 0)
```

So in the C++ the user **has to wait for the target to pick up** before the
button comes alive, and the transfer is a REFER that the peer executes
against a dialog that is already up.

### What there is now

The button comes alive as soon as the target **rings**, and what the user
is told is that the server will finish it:

> The transfer can be completed now — the server will connect you when
> they answer.

That is the whole of the user's request: hear the target ring, press
**Complete transfer**, and let the PBX do the rest.

This is a **deliberate difference from the C++**, and the reason is in the
RFCs rather than in taste.

### Why ringing is enough, and dialling is not

The attended transfer names the dialog it is handing over, so the peer can
bridge to it. A dialog is named by **three** things (RFC 3891 §3.1): its
Call-ID, the tag the peer put on its `To`, and the tag we put on our
`From`.

The peer's tag arrives with the **first response that carries one** — the
`180 Ringing`. So:

| The consultation is | The dialog is named | The transfer can be completed |
|---|---|---|
| dialling | no — no tag yet | **no** |
| ringing | yes | **yes** |
| answered | yes | yes |
| ended | — | no — there is nothing to transfer |

Before the target rings there is **no dialog to point at**. A `Replaces`
without the to-tag names nothing, the server cannot find the call, and it
falls through to the "no route to target" path — the fault M6.3 was
about, and the reason that milestone put the `Replaces` header on the
wire.

So the rule is: **the target has to ring, and it does not have to
answer.**

The rule is enforced twice, on purpose:

* the **app** decides by the state of the consultation — ringing or
  answered means the button is live — and says why when it is not;
* the **SIP layer** checks the dialog itself and refuses with
  `ConsultationNotNamed` ("the consultation has not been named by the
  server yet") rather than sending a REFER that cannot work.

The second check is the backstop. The app's rule is a rule about the
*state*; the SIP layer's rule is a rule about the *dialog*, and the
dialog is the thing the server has to be able to find.

### After the REFER has gone out, the server owns the transfer

This is the part that changed the app's behaviour, and it is the part
that matters most.

Before the REFER goes out, the transfer is **ours**: the consultation is
up, the original leg is on hold, and if the consultation dies the user
is talking to the old peer again.

After the REFER goes out, the transfer is the **server's**. It has been
told to take the consultation over; it holds the transfer, and it reports
how that went over the NOTIFY (RFC 3515 §3.4). The consultation dying is
then what the server does when it bridges — or what the target does when
it gives up — and either way the **server** is the one who says how it
went.

So the app now says:

> The consultation ended — the server has the transfer and will say how it
> went.

and **the hold stays on** until the server says so. Taking it off now
would put the user's voice back on the old peer's line while the server
is bridging. The hold still comes off when the transfer **fails** — that
is the policy that keeps the original call up (§5.6), and it is unchanged.

### The dependency cost: nothing

No new package: a flag on the transfer state, a check on the dialog, and
a rule the RFCs already imply.

### What is *not* in M6.5

* **The user's Asterisk never rings.** It answers `100 Trying` and then
  `200 OK` — it never sends a `180 Ringing`, so on that PBX the target
  goes from *dialling* straight to *answered* and there is no window in
  which the button could be pressed early. The feature is proved against
  the peer in this repository, which holds the call in the early state;
  it has **not** been exercised against a real PBX that rings.
* **The transfer is still the server's to complete.** Nothing here waits
  for the target to answer and then sends a second REFER — the whole
  point is that one REFER is enough, and the server bridges when the
  target picks up.
* **The C++'s rule is not changed.** The reference still waits for the
  answer; this build deliberately does not, and the difference is
  recorded above.

---

## M6.6 — The headers an account puts on its own calls

*"Dynamic headers per accounts. Like X-var1= X-var2= …"*

### What there is now

Every account has its own list of extra headers, and they go out on the
calls that account makes:

| | |
|---|---|
| Where they are edited | the account page, under **CUSTOM HEADERS** |
| Where they go | the **INVITE** of every call that account places |
| What they may be | any header name that is a token (RFC 3261 §20) |
| What the value may be | text, or a variable (§ below) |

The list is the account's own and the order is the user's: `X-var1` first
is `X-var1` first on the wire.

They are edited **with the account**, not on a page of their own. They
are per-account policy, and a policy that lives on another page is a
policy nobody edits — the same reason the account's own ringtone lives
there too (M6.2).

### The value may be a variable

The second half of the request — *"nice to have possibility to use some
app variable as values like $callerid $called"* — is the value being a
**template**:

| Variable | What it is |
|---|---|
| `$callerid` | the name the call goes out under: the display name on our `From`, and the account's user part when there is no display name |
| `$called` | the number that was dialled — what the user typed, before it became a URI |
| `$user` | the account's SIP user part |
| `$account` | the account's label — "Office", "Home" |

So an account can say `X-Dialed-Number: $called` and every call carries
the number it was actually made to.

The template is resolved **when the call goes out**, not when the
account is saved: the same account dials different numbers, and a header
that has to be the same every time is not worth having.

Two rules make this safe:

* **A variable that is not one of ours stays as it was.** `$nosuchthing`
  is left exactly as it is typed, and a value that happens to contain a
  dollar sign — `cost: $100` — does not lose it. A value that silently
  became empty is worse than one that is wrong in the open.
* **A `$` that is not followed by a name is a literal `$`.**

### A header with a broken name does not go out

A header name is a **token** (RFC 3261 §20): printable ASCII without
the separators. `X var1` — with a space — is not a header name at all:
it would split the message in two, and a peer that parses the request
strictly will refuse the whole thing.

So:

* the account page **says so** while the account is open —
  *"X var1 is not a header name — it will not go out."* — and
* the SIP layer **drops it** on the way out.

The rest of the list still goes out. One broken header is worth less
than the call, and a call with no headers at all is a call that cannot
break in this way.

### Where the headers go, and where they do not

They go on the **INVITE** and nowhere else. A header that only means
something on a call is not something the registration should carry, and
the REGISTER goes out exactly as it did before.

An account with **no** headers sends a request with **no** headers — the
header list is `None` rather than an empty list, so the request is
byte-for-byte what it was before the account had any.

### The dependency cost: nothing

No new package: a column in the accounts table (a list of name/value
pairs, stored as JSON — the way the capture allowlist already is), a
pure function in the core for the templates, and the `InviteOption`'s
own `headers` field, which rsipstack has always had.

### What is *not* in M6.6

* **The headers do not go on the REGISTER.** A PBX that wants something
  at sign-in is a different ask; the list here is about calls.
* **The headers are not on the re-INVITE, the BYE or the DTMF.** They
  are the account's own header on the request that starts the call.
* **A header name is not checked against the headers the stack owns.**
  A user who names a header `Contact` gets a second `Contact` on the
  request; the stack's own header is not replaced. The list is for the
  headers the SIP headers do not carry.
* **There is no per-contact header.** The list belongs to the account,
  not to the number that is called — a header that changed with the
  number would be a different feature.

---

## M6.7 — The Busy Lamp Field

*"Blf implementation (asterisk pjsip mostly) left panel below accounts."*

### What a BLF is

A **Busy Lamp Field** is the little light on a desk that says whether a
colleague is free, busy or on a call. It is not a softphone feature
that was invented for this: PJPROJECT has had one for ever
(`pjsua_blf`), and Asterisk serves it.

On Asterisk it is built on **RFC 3903**. The watcher **subscribes** to the
`dialog` event for an address of record, and the server answers with a
`dialog-info+xml` document that lists that address's dialogs:

```xml
<dialog-info xmlns="urn:ietf:params:xml:ns:dialog-info" version="0"
             state="full" entity="sip:105@193.178.169.164">
  <dialog id="h6hhv876a3dsdjf" state="confirmed">
    …
  </dialog>
</dialog-info>
```

Asterisk's own generator puts the state somewhere else — in the text
of a `<state>` child — and both are read:

```xml
<dialog-info xmlns="urn:ietf:params:xml:ns:dialog-info" version="3"
             state="full" entity="sip:105@193.178.169.164:5161">
 <dialog id="105">
  <state>terminated</state>
 </dialog>
</dialog-info>
```

Every time the state changes, the server sends another `NOTIFY` with
the same document. The `dialog` event says what the **address of
record** is doing.

### The event's name is the server's

This is the one thing about RFC 3903 that is worth writing down,
because the first version got it wrong and Asterisk said so:

| | the event |
|---|---|
| RFC 3903 | `dialog-info` |
| PJSUA's own BLF | `dialog-info+simulimit` |
| **Asterisk** | **`dialog`** |

The `Event` header carries the **server's** name for the package. A
server answers **`489 Bad Event`** for a package it does not know — and
`res_pjsip_exten_state` is the module that serves Asterisk's two
events, `presence` and `dialog`.

The body does not follow the event's name: the document that comes back
is still `application/dialog-info+xml`.

Asterisk's side needs three modules, and the watcher's own extension
needs a **hint** in `extensions.conf` — without one, the lamp says
"unavailable" no matter what the server sends:

```
module load res_pjsip_pubsub.so
module load res_pjsip_exten_state.so
module load res_pjsip_dialog_info_body_generator.so
```

```text
; extensions.conf — the hint is what makes the lamp say anything
exten => 105,1,Hint(PJSIP/105)
```

### Two events, two documents, two lamps' worth of truth

This is the second thing about RFC 3903 that is worth writing down,
because the first version got it wrong and the user's own Asterisk
found it: **a lamp needs two events, not one.**

Asterisk serves two, and they answer different questions:

| event | body | says |
|---|---|---|
| `dialog` | `application/dialog-info+xml` | what the extension is **doing** — on a call, ringing, over |
| `presence` | `application/pidf+xml` | whether the extension is **there at all** — registered, or gone |

The two documents look nothing alike, and the difference is the whole
point:

```xml
<!-- the dialog event: a call state -->
<dialog-info xmlns="urn:ietf:params:xml:ns:dialog-info" version="3"
             state="full" entity="sip:105@193.178.169.164:5161">
 <dialog id="105">
  <state>terminated</state>
 </dialog>
</dialog-info>
```

```xml
<!-- the presence event: reachability -->
<presence entity="sip:105@193.178.169.164" xmlns="urn:ietf:params:xml:ns:pidf">
 <note>Ready</note>
 <tuple id="105">
  <status>
   <basic>open</basic>
  </status>
 </tuple>
</presence>
```

**A lamp that only listens to `dialog` can never say "offline".** An
extension whose device is gone has no dialogs, and no dialogs is
*exactly* what "free" looks like — so the busy lamp says "free" about
somebody who is not at their desk, and stays green forever. That is
what the user's own Asterisk was doing: it sends `terminated` for an
extension that is simply not registered, and the lamp read that as
"free".

So the client subscribes to **both**: two SUBSCRIBEs, two Call-IDs, two
dialogs, and the server answers each of them on its own. The `dialog`
event says what the extension is doing; the `presence` event says
whether it is there; the lamp puts the two together:

| | |
|---|---|
| a call is up | **busy** or **ringing** — a call is the stronger fact |
| the device is gone (`closed`) | **offline** |
| there, and no call | **free** |
| nothing has been said | **unknown** |

A server that does not serve one of the two answers `489 Bad Event`,
and the lamp goes on the other one: the `dialog` event alone still
gives *busy*, *ringing* and *free*.

**Both are the server's names.** `Event: dialog` and `Event: presence`
— the RFC's names (`dialog-info`) and PJSUA's (`dialog-info+simulimit`)
are both `489` on Asterisk.

### The panel

The lamps are in the **left panel, below the accounts** — where the
request put them:

```
ACCOUNTS
  Office      registered
  Home        registered
─────────────
EXTENSIONS
  ● 105  00105   busy
  ● 106           free
  ● 107           ringing
  ● 108           offline
```

The lamp is a coloured dot and a word. Green is free, amber is
ringing, red is busy, **dark grey is offline** and **light grey is
unknown**.

The last two matter: a lamp that has never been told anything is
**unknown**, not free, and a lamp that says "free" when the truth is
"we stopped listening" is a lamp that lies. And **offline** is not free
either — it says the colleague's device is gone, which is what the
`presence` event is for and what the `dialog` event alone cannot say.

**The row is a button.** Pressing the extension dials it.

The rows are the account's **watched extensions**, not its live
subscriptions. An extension whose subscription has not been
established is still on the list, and pressing it still dials it: a
lamp is a light on a speed dial, and a speed dial that only works
while the light is on is not a speed dial.

### Which extensions are watched

Each account has its own list, on its own page, and each row has **two**
values:

> **WATCHED EXTENSIONS**
>
> | Watch | Dial | |
> |---|---|---|
> | 101 | 00101 | Remove |
> | 105 | | Remove |
> | 110 | 200 | Remove |

* **Watch** is the extension whose lamp is subscribed to.
* **Dial** is the number that is dialled when the lamp is pressed. It is
  empty by default, and an empty one means "dial the extension itself".
* **Pick up a call that is ringing** is the **prefix** the account uses
  to take a call over — `**` and the watched extension make `**104`
  (M6.24). It is empty by default, and an empty one means the pickup is
  off.

The two are separate because they are separate things. On many
dialplans the extension `101` is not reached by dialling `101`: it is
reached at `00101`, or through a queue at `200`, or through a feature
code at `*300`. The lamp is about the **person**, and the button is
about the **route** to them — so the watched extension and the dialled
number are two fields, and either one can be left out.

They are on the server **that account is registered with** — the same
domain, or the same registrar's host — because the same number on
another server is a different person.

The list is typed. There is no **Use my contacts** button: the
contacts are not in the application yet, and a button that fills a list
from a feature that is not there is a button that cannot do what it
says.

The list is stored with the account, as those two values. A database
from before the second value existed — the list was a plain
`["105", "106"]` — is **read**, not thrown away: each old entry is an
extension to watch with no number of its own. A list that cannot be
read is a list whose lamps go dark and whose speed dials disappear,
and that is not a thing to do to somebody's account.

An account watches nothing until it is told to, and it sends no
subscription at all until it is **registered**: a subscription needs an
endpoint to go out on, and there is no endpoint until the account is
registered. The lamps follow the account — an extension that is added
is watched, and one that is taken out is not — and they go when the
account is unregistered.

### The subscription goes to the registrar's port

The `SUBSCRIBE` names the watched address of record in its
Request-URI, and it names it **exactly as the account has the
registrar** — port and all:

```text
SUBSCRIBE sip:105@193.178.169.164:5161 SIP/2.0
```

A registrar on `:5161` is not on `:5060`. The first version took the
host and dropped the port, and the subscription went to a port where
nobody was listening — which the user found against their own Asterisk.
The Request-URI is now built by `normalise_sip_target`, the same
function the call path uses for a dialled number, so the two cannot
drift apart.

The account's **own** address of record is a different thing and keeps
its old shape — `sip:104@193.178.169.164`, with no port. An address of
record is a name, not a destination; the port lives in the registrar,
where the requests actually go.

### The subscription has to authenticate

Asterisk does not serve the event package to an anonymous client. It
answers the first `SUBSCRIBE` with **`401 Unauthorized`** and a digest
challenge, and the client has to answer it with the account's
credentials and send the subscription again:

```text
SUBSCRIBE sip:105@193.178.169.164:5161 SIP/2.0
…
SIP/2.0 401 Unauthorized
WWW-Authenticate: Digest realm="asterisk", nonce="…", algorithm=MD5, qop="auth"

SUBSCRIBE sip:105@193.178.169.164:5161 SIP/2.0
Authorization: Digest username="104", realm="asterisk", nonce="…", uri="sip:105@193.178.169.164:5161", response="…", algorithm=MD5, cnonce="…", opaque="…", qop=auth, nc=00000001
…
SIP/2.0 202 Accepted
```

The retry is the **same dialog** — the same Call-ID and the same `From`
tag — with a new CSeq and a new branch, because a request that is sent
again is a new request (RFC 3261 §8.1.3.2).

The digest is computed over the Request-URI **as it went out**: a
server that recomputes it over anything else answers `403`, and the
lamp stays dark. The realm is the one the **server** named, the
algorithm is the one **it** asked for, and the algorithm is echoed back
with the server's own spelling, because RFC 7616 §3.4.1 says so.

The refresh is an in-dialog SUBSCRIBE, and it is challenged in exactly
the same way — so the answer to the challenge is not a one-off for the
first request: every SUBSCRIBE this client sends can be challenged, and
every one of them is answered.

### rsipstack has no out-of-dialog SUBSCRIBE

This is the part that had to be built. rsipstack 0.7.9 has
`ClientSubscriptionDialog` and a `get_or_create_client_subscription`,
but nothing creates one: there is no API that sends an out-of-dialog
SUBSCRIBE.

So the request is built here, out of the pieces the stack does have:

* `EndpointInner::make_request` builds it — it knows the Via, the
  branch and the User-Agent;
* `Transaction::new_client` carries it, and the `202 Accepted` is
  read from the transaction;
* `Event`, `Accept`, `Expires` and the `Contact` are added on top.

Two details that are easy to get wrong and that the tests pin down:

* **The request is built _once_.** The Call-ID it carries is the one
  the subscription is registered under, and the `NOTIFY` comes back on
  it. A request built twice carries two Call-IDs, and the lamp never
  hears from the server.
* **The subscription is registered _before_ the SUBSCRIBE goes out.**
  The server is allowed to send the first `NOTIFY` before the `202
  Accepted` has been read, and a lamp that missed it would show the
  wrong thing.

A `NOTIFY` is an **in-dialog** request — it carries a To tag — so it
is matched to its subscription by the **Call-ID**, and the check
happens before the in-dialog branch of the incoming router. A
subscription whose `NOTIFY`s are answered with `481` is a subscription
the server gives up on.

### The refresh

A subscription has a lifetime, and it is refreshed before it runs out:
the refresh is an in-dialog SUBSCRIBE with the **same Call-ID and the
same two tags** and a new CSeq (RFC 6665 §4). A subscription that is
not refreshed ends, and a lamp that has gone dark says "free" when the
truth is "we stopped listening".

### The document is read by hand

The XML is parsed in the core, by a small scanner that reads the
state of every `<dialog>` element and the `id` that names it.

**No XML crate was added**, and that was a decision rather than an
accident. The document is machine-generated and its shape is fixed: a
state of some kind on each `<dialog>`, and nothing else that a lamp
cares about. The scanner handles the three things that could make it
misread — a **comment** that contains the text `<dialog
state="confirmed">`, a **CDATA** section, and an attribute whose name
merely **starts** the same (`stateful` is not `state`) — and the
entities are undone.

The `full` and `partial` documents are told apart, because they mean
different things: a **full** document replaces everything that is known,
and a **partial** one changes only the dialogs it mentions. A partial
document that ends one dialog leaves the others alone.

### The state comes in two shapes, and both are read

This is the bug the user's own Asterisk found, and it is worth
writing down: **the state is not in one place.**

RFC 3903 puts it in an **attribute** of the `<dialog>`:

```xml
<dialog id="105" state="confirmed">
```

Asterisk's `res_pjsip_dialog_info_body_generator` puts it in the
**text** of a `<state>` **child**:

```xml
<dialog id="105">
 <state>terminated</state>
</dialog>
```

The user's Asterisk sends the second one — `version="3"`, the
extension itself as the `id`, and the state as the element's text. A
reader that only knows the first shape reads *nothing* out of the
second: the lamp stays green through every state change, and the log
says `state=Available` on every single `NOTIFY`, because that is what
an unread state looks like.

Both shapes are read now. The attribute wins when both are there —
the RFC shape is the more specific one — and a `<state>` element under
a dialog that has no attribute of its own is that dialog's state.

**A dialog the server named but said nothing about is not free.** It
is **unknown**, and the lamp says so: "we were told there is a dialog
and we were not told what it is" is not the same claim as "there is no
call".

### The presence document is read by hand too

The `presence` event's document is PIDF (RFC 3863), and the scanner
that reads the `dialog-info` one reads this as well: a `<tuple>` for
each device, and a `<basic>` under the tuple's `<status>` that says
whether that device is reachable — `open` or `closed`.

The rules are the same ones. **One device that is there is enough** —
an address of record with two devices, one registered and one not, is
an extension that is at its desk, so `open` wins over `closed`. And a
document that says nothing about the basic status is **unknown**, not
"there": a lamp that says "free" about somebody it has not heard from
is a lamp that lies.

The `full` and `partial` documents are told apart, because they mean
different things: a **full** document replaces everything that is known,
and a **partial** one changes only the dialogs it mentions. A partial
document that ends one dialog leaves the others alone.

### The dependency cost: nothing

No new package: the RFC 3903 document is read by a function in the
core, the SUBSCRIBE is built from the stack's own pieces, and the
lamps are a list in the session.

### What is *not* in M6.7

* **The subscription has been seen against a real Asterisk; a lamp that
  changes has not.** The user's own Asterisk 22.8.0 answered the
  `SUBSCRIBE` with `401`, was answered with the account's digest, took
  the retry with the same Call-ID, answered `202 Accepted`, and has been
  sending `NOTIFY` documents since — the mechanism is no longer
  hypothetical. What has **not** been watched is a lamp that actually
  *changes*: the server puts the state in the text of a `<state>`
  child, which the first reader did not read at all, so the lamp sat
  green through every document. That reader is fixed (see above), but
  the proof that a real `confirmed` turns the lamp red is still owed.
  Two things on the server are still worth checking: that
  `res_pjsip_exten_state` and `res_pjsip_dialog_info_body_generator`
  are loaded, and that the watched extension has a **hint** in
  `extensions.conf` — without a hint the state is always *unavailable*.
* **The lamps are not the accounts' own devices.** The `dialog` event
  says what the **address of record** is doing, not what each of its
  devices is doing separately. Watching one's own desk phone as a
  separate device is a different subscription.
* **There is no lamp for an extension that is not on the list.** The
  panel shows what the account watches, and nothing else.
* **The lamp is not a presence.** It says whether there is a call, and
  whether the device is registered; it does not say whether the person
  is at their desk, and it does not go away when they are free but away
  from the phone. A colleague who is on a call from their mobile is
  **busy**, not offline, and a colleague whose desk phone is
  unregistered is **offline** even if they are in the building.

---

## M6.8 — The account page you can get through

*"The problem is in usability of adding new account. First expanded with
the headers and blf. No way to scroll or collapse persisting account."*

The account editor is **one long column**: the ten fields, the custom
headers, the watched extensions, the buttons, the registration, the form
for another account and the paths. It did not scroll, and the two blocks
that grow with the account — the headers and the lamps — could not be
folded away.

So the first account, the one with a dozen headers and a dozen watched
extensions, filled the page twice over, and the form for the **next**
account was somewhere below the bottom of the window with no way to get
to it. There was no scrolling and nothing to collapse.

Three things changed, and they are all in the interface:

* **The account page scrolls.** A field that cannot be reached is a
  field that does not exist, and the settings page has scrolled since
  M6.1 — the account page had not, and now it does.
* **The headers and the lamps fold away.** `CUSTOM HEADERS` and
  `WATCHED EXTENSIONS` are collapsible blocks, and the account
  underneath them is a page of its own again. (M6.9 folded them to
  begin with, and gave the ringtone a block of its own.)
* **The **+ Add** button brings the form with it.** It opens the form
  for another account *and* scrolls the page to it, so the button that
  says "add" puts the place to add in front of the user. The form
  closes again once the account is saved, because a form that stays
  open is a form that gets the same account saved twice.

Nothing on the wire changed, and nothing in the database did: the same
fields, the same headers, the same lamps, the same account.

### What is proved

* **The page scrolls.** The form for another account is below the fold
  in a short window — it is not painted at all — and after the **+ Add**
  button is pressed it is on the screen: the page scrolled to it.
* **The headers and the lamps fold away.** Clicking `CUSTOM HEADERS`
  takes the header rows with it; clicking `WATCHED EXTENSIONS` takes
  the watched extensions with it. Both are folded away *by the user*
  as well as by the app — the block opens again when it is asked for.
* **The **+ Add** button opens the form**, and the form's own **Add**
  button is there when it is open.

---

## M6.9 — Every account is a group

*"Hello. Nice. Lets fix some ui issue — now to see all field for second and
more accounts."*

*"Second and after accounts simplified. Let's redo to expandable group for
accounts — expand 104 — headers — ring tone; second have all registration
field and also expandable and grouped. BLF should also have a link to
account: like 105 — from acc 104 and so on."*

M6.8 made the account page fit on the screen. It did not make the **second**
account fit on it: the page showed the **selected** account and nothing
else, so a second account had no fields at all — it could not be looked at,
and it could not be changed.

The page is now a list of **groups**, one per account:

* **The selected account is open.** Its group shows the whole form.
* **The others are folded to their title.** The title carries the account's
  name, its user and server, and its registration state — so a folded
  account still says who it is and whether it is up.
* **A folded account keeps all of its fields.** Unfolding it is one click on
  the arrow, and the fields are the same fields the first account has.
* **Clicking the title picks the account.** The lamps in the left panel and
  the registration follow the pick, the group's own **Register** and
  **Unregister** buttons act on **that** account, and the account picked
  before it folds away — so adding an account does not make the page long
  again.

Inside a group, the parts that grow with the account are **groups of their
own** — `RING TONE`, `CUSTOM HEADERS` and `WATCHED EXTENSIONS` — folded
away until they are asked for. The ten registration fields stay in the
open, because they are what an account *is*.

Each account also has a **form of its own** now. One shared draft meant that
a field typed into the second account could be written into the first when
the form was saved; every account has its own draft, its own **Save** and
**Revert**, and its own ringtone.

And the **lamps say whose they are**. The panel in the left side lists the
watched extensions of **every** account, each row saying the account it
belongs to — by the account's own number, the same number the list of
accounts gives it:

```
●  1  105  1  unknown
```

The same extension watched by two accounts is two lamps — one per
subscription — and the user can tell them apart. Pressing a lamp dials from
the account that watches it.

### What is proved

* **Every account is a group.** With two accounts, both titles are on the
  page; the selected one's fields are on the page and the other one's are
  not, until it is picked.
* **The title picks the account and opens its group.** Clicking the title
  of the second account makes it the selected one, its fields come with it,
  and the first account's fields fold away.
* **Each account keeps a form of its own.** A field written into one
  account's form is not in the other's, and saving one account leaves the
  other exactly as it was in the store.
* **The lamps say whose they are.** Both accounts' lamps are in the panel,
  and each carries the number of the account that watches it.
* **The blocks still fold.** The ringtone, the headers and the lamps are
  folded away to begin with, and they open when they are asked for.

Nothing on the wire changed, and nothing in the database did: the same
fields, the same headers, the same lamps, the same accounts. What changed
is that **every** account can now be seen and changed.

---

## M6.10 — The account is made with everything it is, and everything has a number

*"Could we modify a bit account creation. I would like to see params Domain,
Outbound proxy, Caller name header, Dialled number header on adding account."*

*"Another one thing let's add indexes to account to have space — like Accounts
1 104, 2 105; Extensions 104 1, 105 1."*

Two things, and both of them are about telling one account from another.

**The form that makes an account now says everything the account is.** It
had the label, the registrar, the user, the password and the transport —
and the domain, the proxy and the two header names were left for the
editor. So an account was made in two steps, and the second step was
easy to forget. The form now carries all nine, and the account it makes
has them from the first second.

The editor still lets them be changed afterwards: a domain that was typed
wrong is a domain that should be fixable without throwing the account
away.

**Everything is numbered.** The accounts in the list on the left are
numbered `1`, `2`, … and the title of the account's group on the account
page carries the same number. Two accounts that are both called "104" are
two accounts nobody can tell apart, and a number is a name both of them
can say out loud.

The lamps are numbered too, and **each account counts its own lamps**: the
first account's lamps are 1, 2, 3 and the second account's lamps are 1, 2,
3 again. A lamp's number says *which lamp of which account* it is:

```
●  1  104  1  busy
```

The row is the lamp, the account's number, the extension, the lamp's own
number and what the lamp says — one line, and the account's name is not on
it any more: the number says whose lamp it is, and the number is a name
that fits.

One more thing fell out of it: the **+ Add** button scrolls to the form's
*title*, and the page then grows under it — the account's own group opens
at the same time — so the form's own **Add** button ended up below the
fold. The page now keeps the whole form in view while it settles.

### What is proved

* **The form says all four settings, and the account has them.** The form
  is opened through the **+ Add** button, filled in, and the account that
  comes out of the store has the domain, the proxy and the two header
  names.
* **The accounts are numbered.** The list says `1  <account>` and
  `2  <account>`, in the order the accounts are listed.
* **Each lamp is numbered in its own account.** The first account's first
  lamp is 1, its second is 2, and the second account's first lamp is 1
  again.

---

## M6.11 — The lamp is one line

*"Let's remove 'from acc 104 · unknown'"*

The lamp in the left panel was two lines: the lamp itself, and under it
the account it came from and what it said.

```
● 105  00105
  from acc 104 · unknown
```

The second line was a sentence, and a sentence in a narrow panel is a
sentence whose last word is cut off. It is also, now, unnecessary: the
account is named by its **number** — the same number the list of accounts
gives it — so the line said a thing the row already says.

The row is one line now:

```
●  1  105  1  unknown
```

The lamp and its colour, the account's number, the extension, the lamp's
own number in that account's list, and what the lamp says. The number
that is dialled is still there when it is not the extension itself — an
account that watches 105 and dials 00105 says so — and the state word is
coloured like the lamp, so the row can be read without reading it.

### What is proved

* **The lamp is one line.** There is no `from acc …` line under it any
  more.
* **The account's number is on the row.** The number before the extension
  is the number of the account that watches it — the same number the list
  of accounts gives that account.
* **The lamp's own number is still there**, and the state word with it.

---

## M6.12 — Opus

*"What is about addin opus codec (or discuss it at least)"*

G.711 and G.722 are **companders**: a sample becomes a code on a
logarithmic curve, and the curve is the whole codec. Opus is not a
curve at all. It is a modern codec (RFC 6716) that looks at a whole
frame of speech, decides whether to code it as speech (SILK) or as
music (CELT), and codes it with a transform coder.

It is also the codec every phone has wanted for twenty years and no
phone had: wideband speech at a third of G.711's bandwidth.

### What it looks like on the wire

Three things about Opus are different from the G.711 pair, and all
three had to be changed in this build.

**It has no static payload type.** RFC 7587 §4.1 makes it a dynamic
one, and 111 is the number every implementation settled on. The
offer says:

```
m=audio 41234 RTP/AVP 0 8 9 111
a=rtpmap:0 PCMU/8000
a=rtpmap:8 PCMA/8000
a=rtpmap:9 G722/8000
a=rtpmap:111 opus/48000/2
a=fmtp:111 minptime=10;useinbandfec=1;sprop-stereo=0
```

The rtpmap of Opus is **always** `opus/48000/2` — two channels, 48 kHz
— whatever the stream actually carries. RFC 7587 §4.1 fixes it so that
every implementation reads the same line. The answer echoes the
peer's own line back, channel count and all: an answer that dropped
the `/2` would be saying something different from the offer, and that
was a bug this milestone fixed (the SDP builder kept the encoding name
and the clock rate and threw the rest away).

**Its packets are not all the same size.** A frame of silence is a
handful of bytes and a frame of speech is a couple of hundred, and the
payload is never padded out. So the RTP layer can no longer assume
that a frame is 160 bytes:

* the MTU is the header plus the **largest** an Opus packet may be
  (1275 bytes, RFC 6716 §4.3) and not 172;
* the payloader is `rtc`'s own `OpusPayloader`, which puts one whole
  frame in one packet and never fragments it (RFC 7587 §4.2);
* the sender takes the codec's frame size from the codec.

**Its clock is not the rate of its audio.** The RTP clock of an Opus
stream is 48 kHz and a frame is 20 ms, so the timestamp advances by
**960** ticks every frame — six times the G.711 step, and not the
number of samples the codec was fed.

### What it is coded at

The codec is fed **16 kHz** and codes it in **SILK**, the speech
mode. That is the classic VoIP configuration: wideband speech at
24 kbit/s, against the 64 kbit/s that G.711 and G.722 each spend on
less.

The RTP clock is still 48 kHz — RFC 7587 §4.1 does not allow anything
else — and the encoder's own rate is not signalled anywhere, because
it is not a media parameter: the decoder at the other end resamples
to whatever it wants. This is the same split G.722 already has (16 kHz
of audio on an 8 kHz clock), and the build already knew how to carry
it.

The alternatives were measured rather than argued about:

| Mode | Speech | Silence | Note |
|---|---|---|---|
| SILK at 16 kHz (SILK-only) | ~50 bytes | ~8 bytes | **chosen** — speech mode, and the in-band FEC is real |
| CELT at 48 kHz | ~96 bytes | ~5 bytes | full band, but no SILK and so no FEC |
| Hybrid at 48 kHz | ~127 bytes | ~89 bytes | the VoIP mode at 48 kHz — the silence costs as much as the speech |

### The in-band error correction

`useinbandfec=1` is in the offer, and the encoder is told to do it: a
copy of the last frame goes inside this one, and a peer that loses a
single packet can repair it from the packet after it. The line in the
SDP is not a wish — it is what the encoder does.

### The lost frame

Opus conceals a lost frame itself. There is no silence code and no
byte to send: **an empty packet is the signal** that the frame never
arrived (RFC 6716 §4.4), and the decoder runs its own packet-loss
concealment on it. The G.711 silence code and the G.722
"no change" byte are still there for the two codecs that need them.

### The channels

The build sends **one** channel and says so: `sprop-stereo=0`. A peer
that sends stereo is not a problem — `rusty-opus` decodes a stereo
stream into mono the way libopus does, averaging the two channels, so
the decoder is the same one either way.

### The codec itself

`rusty-opus` 1.1.1: a pure-Rust port of libopus, no C, no FFI, and
**no dependencies of its own**. It is the whole of libopus — SILK,
CELT, the hybrid mode, the in-band FEC and the packet-loss
concealment — compiled from Rust.

The encoder is set up for voice (`Application::Voip`), at 24 kbit/s,
with the in-band FEC on and a packet loss of 5 % assumed. The decoder
is told the same rate, so the two ends agree on what a frame is.

### What is proved

* **The codec speaks Opus.** The offer names it on 111 with
  `opus/48000/2` and the parameters RFC 7587 §7 asks for; the answer
  to an Opus offer is Opus, with the channel count and the parameters.
* **A frame survives the round trip.** 320 samples of 16 kHz audio go
  into the encoder, one Opus packet comes out, and 320 samples come
  back — and the signal is still the signal (the round trip measures
  better than 15 dB of signal-to-noise at the codec's own delay).
* **The packet is the size the codec chose.** A frame of speech and a
  frame of silence are different sizes, and both go on the wire
  unchanged, in one packet each.
* **The clock is right.** The Opus timestamp advances by 960 — 20 ms
  of the 48 kHz clock — and not by the 320 samples the codec was fed.
* **A lost frame is concealed.** An empty packet is the signal, and
  the concealment comes back the right number of samples long.
* **It works end to end.** A session pair over the loopback carries an
  Opus frame from one to the other, and the peer hears the tone.

### What is *not* in M6.12

* **It cannot be tested against the user's own PBX.** Asterisk 22.8.0
  has no Opus: `codec_opus` is an external Digium module and it is
  `defaultenabled=no` in `codecs/codecs.xml`. Until that module is
  downloaded and built into the PBX, a call to it will still be
  answered with G.722/PCMA/PCMU — which is what the capture shows.
  The codec is proved here by its own round trip and over the
  loopback, not against the PBX.
* **Opus is last in the offer.** The order is *our* preference and the
  peer has the last word — an answer that names Opus alone is answered
  with Opus whatever the order says — but a peer that offers several
  gets the codec that is known to work against a real PBX. The
  settings page has buttons that move Opus up for anybody who wants it
  first.

---

## M6.13 — The button that says whether the account is ready

*"Softphone should have call_enter button with select Ready Online Pause with per acoount selection and additional settings: 1) dial some code 2) run a script (screen capture for example) 3) run some http query 4) plugin selected (bitrix creatio and so on in the future)"*

> **This is what M6.13 did.** [M6.14](#m614--the-statuses-are-the-users-and-the-hook-is-on-the-status)
> took it further: the list of statuses moved into the settings and became
> the user's own, the hook moved onto the status, and the button moved into
> the accounts list.

### The button

Every account has a **status**, and the status is one of three words:

| Status | What it means |
|---|---|
| **Ready** | the extension is free and takes calls |
| **Online** | the extension is on the line |
| **Pause** | the extension is not taking calls |

The status is the **account's own**: it is stored with the account, and
two accounts on the same server can be in different states — that is
the ordinary case, not an exception.

The button is in the account's **title** on the account page, and it
says what the status is and lets the user pick another one. It is in
the title and not in the body because the body folds away: a status
that is only visible when the group is open is a status nobody can
see. The left panel shows the same state as a **lamp** next to every
account, so all of them can be read at a glance.

```
1  ● Office                    ● Ready
```

### The action

The status is a switch, and the **action** is what the switch is wired
to. Each account has one, and it is set in the **STATUS** group of the
account's editor:

| Kind | What happens when the status is set |
|---|---|
| **Dial a code** | the code is sent as **DTMF** if a call is up on the account, and **called** if there is none |
| **Run a script** | the command runs, as it would be typed in a console |
| **Run an HTTP query** | the URL is fetched with `GET` |
| **Use a plugin** | nothing yet — §8 of the brief puts the plugin host out of scope |

The point of the action is that the **state lives outside the
softphone**. A user who is ready tells the PBX so with a feature code
(`*51`), and a user who is online tells a CRM so with an HTTP query.
The softphone's own button is the switch, and the action is the wire
from it to the thing that actually keeps the state.

### The code: DTMF if a call is up, a call if there is not

The code is the one that has to work in both places, because the user
does not know which of the two they are in when they press the button:

* a call **is up** on the account — the code goes out as DTMF on that
  call, digit by digit, and the peer hears it;
* there is **no call** up — the code is called, on that account.

### The script and the query do not wait for the interface

A script that takes ten seconds and a server that does not answer are
both things the user must not be kept waiting for, and §3 of the brief
says the interface thread never waits for anything. So both run on a
thread of their own, and what they say arrives on a channel and is
read at the top of the frame:

```
Office: the command ran.
Office: the query answered 200.
```

The script goes through the system's own shell — `cmd /C` on Windows,
`sh -c` elsewhere — so that a path with a space in it, a redirect or a
pipeline works the way it does in a console. A screen capture is
usually a command with arguments and a path in it, and splitting those
by hand would be a worse parser than the one the user already has.

### The plugin is stored, and says it is not there yet

The kind is there, the name is stored, and the button says what it
says:

```
The plugin bitrix is not there yet — the plugin host is out of scope.
```

§8 of the brief puts the plugin host out of scope, and the C++'s
plugin seam is §3's (`CallEvent` JSON and
`AccountProfile.crm_preset_id`). A plugin that pretends to work is
worse than one that says it is not there yet — so this is what it
does.

### Where it is stored

Two columns in the `accounts` table:

| Column | What it holds |
|---|---|
| `status` | `ready`, `online` or `pause` |
| `status_action` | the action, as JSON — a kind and a value |

An account that is already in the table gets `ready` when the schema
is brought up to date: that is the state a phone is in when nobody has
said otherwise. An action that cannot be read is a warning and not a
failure — an account whose status is lost is a phone that is "Ready"
when the user has it "Paused".

### What is proved

* **The status is the account's own, and it is stored.** Setting it
  saves it, and it comes back out of the store.
* **The button says the status.** The account page carries the button,
  and it says "Online" when the account is online.
* **The action is saved with the account.** The editor's form holds the
  kind and the value, and the value survives the round trip.
* **The code is dialled when there is no call up**, and it is the
  account's own code that is dialled.
* **A script runs, and says what it did** — on a thread of its own,
  with the report coming back on the channel.
* **A plugin says it is not there yet**, rather than pretending.

### The dependency cost: six packages

`ureq` is the HTTP client, and it is the only new dependency:

| Package | Why it is there |
|---|---|
| `ureq` | the client itself |
| `ureq-proto` | its protocol layer |
| `http` | the HTTP types |
| `httparse` | the parser |
| `utf8-zero` | a zero-copy string helper it uses |
| `webpki-roots` | the root certificates for TLS |

The lock file grew by exactly those six — 587 → 593 entries — and the
per-target tree by six package names: Windows 312 → 318, Linux 392 →
398. The TLS is `rustls`, which was **already in the tree** for
rsipstack, so what is new is the client and the root certificates.

`ureq` is pure Rust, blocking, and small — and it is blocking on
purpose: the action runs on a thread of its own, so nothing waits for
it, and a blocking client is simpler than an async one. It declares
`rust-version = "1.85"`, which is this workspace's floor.

### What is *not* in M6.13

* **The status does not change what the softphone does.** A paused
  account is still dialled and its lamps still say what they say: the
  state lives in the PBX, and the action is what tells it.
* **The plugin is not run.** It is stored and it says so.
* **The script is not sandboxed.** It runs as the user typed it, with
  the user's own rights — which is what "run a script" means, and why
  the setting is per-account and not something the app does to itself.

---

## M6.14 — The statuses are the user's, and the hook is on the status

*"Better to add status selector to accounts. Https query might need put post or patch method. Also statuses should be configurable per status — Online dials 101, Pause dials 555. Possible it needs to be main settings for all accounts. So user adds inline status with hooks on that. Maybe with a color selection."*

M6.13 gave every account a status out of three and a hook of its own. This
milestone makes both of them the **user's**:

* the status is picked **in the accounts list**, not only in the account's
  title;
* the list of statuses is **global** — the user's own, in the main settings,
  with a status of their own added inline;
* the **hook belongs to the status**, not to the account: "Online dials 101"
  is one line and it holds for every account that is online;
* each status has a **colour** of its own;
* the HTTP hook has a **method** and a **body**: `GET`, `POST`, `PUT`,
  `PATCH` or `DELETE`.

(The fifth part of that message — *the history says which account the call
was on* — is [M6.15](#m615--the-history-says-which-account-the-call-was-on).)

### The status is picked in the accounts list

The left panel shows a lamp next to every account, and M6.13 left the
button that changes the status in the account's title on the account page.
That is two places to look, and the second one is a page away from the
list that says which account is in which state.

The lamp in the list **is** the button now:

```
● 1  Office
● 2  Home
```

The lamp comes first, the way the lamps of the Busy Lamp Field do below
it: a lamp that is pushed off the edge of the panel is a lamp nobody can
click, and this one is the button the status is picked with.

Clicking it opens the list of the user's statuses, and picking one sets the
status of that account and runs the hook of the status. The account's title
keeps its own button — it says *which* state the account is in, in words —
and both of them offer the same list.

### The statuses are the user's

The settings page has a **STATUSES** section. The three that come with the
app — **Ready**, **Online** and **Pause** — are the start of the list and
not the whole of it, and every one of them can be renamed, recoloured and
given a hook of its own. **+ Add a status** adds one of the user's own.

Each status is a **name**, a **colour** and a **hook**:

```
● Ready            #4cc06a                                    ×
  When set  [Nothing ▾]
● Online           #d8a630                                    ×
  When set  [Dial a code ▾]  [101                    ]
● Pause            #808080                                    ×
  When set  [Run an HTTP query ▾]  [https://crm/api/state]  [PATCH ▾]  [{"state":"pause"}]
● In a meeting     #9b59b6                                    ×
  When set  [Run a script ▾]  [capture.exe --screen]
```

The colour is a word of hex and a row of swatches: a lamp that is only ever
green or grey is a lamp that says very little.

The list is **global** — every account uses it. A state of the user is a
state of the user, not a state of one account, and two accounts of the same
person are the same person.

### The hook is on the status

This is the part that changed the shape of the feature. In M6.13 the hook
was on the **account**, which meant "the same line written down once for
every account the user has" — and the moment the user has two accounts, the
two lines can disagree.

Now the hook is on the **status**:

| Kind | What happens when the status is set |
|---|---|
| **Dial a code** | the code is sent as **DTMF** if a call is up on the account, and **called** if there is none |
| **Run a script** | the command runs, as it would be typed in a console |
| **Run an HTTP query** | the URL is fetched with the method and the body the user chose |
| **Use a plugin** | nothing yet — §8 of the brief puts the plugin host out of scope |

So "Online dials 101" and "Pause dials 555" are two lines in the settings,
and they hold for every account.

### The HTTP hook has a method and a body

A `GET` is what a status that only *reports* needs. A CRM that is told to
change something wants a `PATCH`, and a `GET` that changes something is a
request that anything which reads the log can repeat.

So the HTTP hook carries the method — `GET`, `POST`, `PUT`, `PATCH` or
`DELETE` — and a body. The body goes with the methods that carry one: a
`GET` and a `DELETE` carry none.

The method is proved against a server of the app's own: the test starts a
socket, sends a request through the hook, and reads the request line and
the body off the wire.

```
POST /state HTTP/1.1
{"state":"online"}
```

### The old per-account hook is moved, not lost

An account saved by M6.13 has a hook of its own, in a column of its own.
That hook is the user's configuration, and it is **read** — not thrown away:
the hook moves onto the status the account was in, and it moves for every
account, which is what the hook was always about.

* a status that has a hook of its own **keeps it** — the user wrote that one
  last, and it is the one they meant;
* the old HTTP action was a URL and nothing else (`{"http":"…"}`), and it is
  read as a **GET**: a user who had one had a GET;
* the column is emptied afterwards, so the two cannot both say what
  happens.

### Where it is stored

The statuses are in the **settings file**, in a `statuses` section:

```json
"statuses": [
  { "id": "ready",  "name": "Ready",  "colour": "#4cc06a",
    "actionKind": "",   "actionValue": "", "actionMethod": "GET", "actionBody": "" },
  { "id": "online", "name": "Online", "colour": "#d8a630",
    "actionKind": "dial", "actionValue": "101", "actionMethod": "GET", "actionBody": "" }
]
```

The fields are plain strings on purpose: this is a document a user may edit
by hand, and a file that says `"actionKind": "http"` says what it means.

The account's row holds the **id** of the status and nothing else:

| Column | What it holds |
|---|---|
| `status` | the id of a status — `ready`, `online`, `pause`, or one of the user's own |

The `status_action` column is left where it is and is **not read any more**:
the hook is on the status, and the migration above empties it.

A settings file that has no `statuses` section — one written by an older
build — gets the three that come with the app. A hand-edited one is put
right: a status with no id gets one made from its name, a status with no
name gets one made from its id, two statuses with one id get one of them a
new id, and the three built-ins are put back if they are missing.

An id never changes: a user who renames "Pause" to "Не беспокоить" has
renamed the same status, and the accounts that are in it are still in it.

### What is proved

* **The status is picked in the accounts list** — the lamp is a button, and
  it offers the user's statuses.
* **The statuses are the user's** — a status of their own can be added, and
  it is in the list from then on; the built-ins cannot be taken away,
  because they are what an account falls back to.
* **The hook belongs to the status** — "Pause dials 555" is one line, and
  the code is dialled when the account is put into that status.
* **The status is stored as an id**, and a status of the user's own is a
  status like any other.
* **A status that is not in the list is not a status**: the account goes
  back to the default one.
* **The HTTP hook carries its method and its body** — proved against a
  server of the app's own, which reads the request line and the body off
  the wire.
* **The old per-account hook is moved onto the status**, and a status that
  has a hook of its own keeps it.
* **The settings file round-trips**: the statuses, their colours and their
  hooks come back out of it.

### The dependency cost: nothing

No new package: `ureq` was already in the tree for M6.13, and a method is
one more arm of a `match`. The lock file and the per-target tree are
unchanged — 593 entries, 318 package names for Windows.

### What is *not* in M6.14

* **The history does not say which account the call was on.** That is
  M6.15.
* **The status does not change what the softphone does.** A paused account
  is still dialled and its lamps still say what they say: the state lives in
  the PBX, and the hook is what tells it.
* **The plugin is not run.** It is stored and it says so.
* **The colours are not picked from a full colour wheel.** There is a hex
  field and eight swatches — the eight the lamps of the Busy Lamp Field
  use, and a few more.
* **The script is not sandboxed.** It runs as the user typed it, with the
  user's own rights — which is what "run a script" means.

---

## M6.15 — The history says which account the call was on

*"Also used account should be presented in the history."*

### The column

The history table had no account column, and it needed one: **two accounts
of the same person are two accounts**, and a call the user cannot place is
a call they cannot account for. Which extension rang is half the story of
a call; the other half is whose line it came in on.

```
dir  Number    Account   Duration  Time   code  status
 ←   6661      Office    0:42      03:12  200   OK
 →   6666      Home      —         04:01  486   Busy
```

The account is named the way the accounts list names it — the label, or
the extension when there is no label — and it sits right after the number,
because the number and the account are the two things a row is about.

### An account that is gone

The user removes an account, and the calls that were on it are still in
the history. A dash is the truth there: the call is still in the history
and the account it was on is not there to be named.

### The details say it too

The expanded row carries the account as well, under the URI and the
dialled number:

```
6661 — 16 Nov 2026, 03:12:41
URI: sip:6661@193.178.169.164
Dialled: 104
Account: Office
Started: 16 Nov 2026, 03:12:41
Ended: 16 Nov 2026, 03:13:23
```

### The data was already there

The `calls` table has had an `account_id` column since M3 — it is the
account's UUID, and the C++ keeps pjsip's integer account id in the same
place. Nothing was stored wrongly and nothing had to be migrated: the
history only had to **show** what it already had.

The name is resolved against the accounts the app has, at the moment the
row is drawn. A record whose account is not among them is a dash.

### What is proved

* **The table has an Account column**, and it is next to the number.
* **The row names the account it was on**, in that column — the test
  checks the *place* as well as the name, because the name is in the
  accounts list too.
* **An account that is gone is a dash**, and the details say so.

### The dependency cost: nothing

No new package, and nothing new in the storage: the column that holds the
account was there since M3.

### What is *not* in M6.15

* **The history is not filtered by account.** The account is said, not
  offered as a filter — the search box and the direction chips are the
  filters there are.
* **The old rows are not renamed.** A call from before the accounts had
  names is a call with an id in it, and the id is not a name.

---

## M6.16 — The capture starts when the agent is ready

*"Let's add screen capture script cmd to some status. Statuses: 'ready' —
attach script: `script start ffmpeg blah start`, `script end ffmpeg stop`.
With some simple control if script is running, like run file in the
directory (please suggest variants)."*

### The action and the capture, together

M6.14 gave every status **one** hook: what the softphone does when the
status is set — the dial that tells the PBX that the agent is ready.
A capture needs a **second** thing, and it is not another hook: it is
the user's **own command**, and it runs **at the same time** as the
action.

So every status carries three things:

| | What it is | When it runs |
|---|---|---|
| the **action** | the dial, the HTTP query, the plugin — the app's own business | when the status is set |
| the **start script** | a command of the user's own — the capture | when the status is set |
| the **stop script** | a command of the user's own — the capture stops | when the status is **left**, and when the app closes |

Setting "Ready" therefore does two things in the same breath:

```text
User sets "Ready"
  → the softphone dials the server, or fetches the URL   (the action)
  → and the screen capture starts                        (the start script)
```

and setting "Pause" (or any other status) runs the **stop script** of
the status that is being left — the capture that Ready started stops.

Any status can carry the pair, not only Ready: the start and the stop
are attached to a status of the user's own as well as to the three that
come with the app.

The **stop script** is what makes the capture end by itself, and it is
what the app runs when the window closes: a capture that is left
running with nobody watching it is a capture nobody wanted. The app
waits for it (§3 is about the interface thread, and the closing of the
window is the one place where there is no frame after it), but only for
two seconds: a script that hangs must not keep the window from
closing.

### The trigger: every time, or only when it becomes active

The **start script** has a trigger of its own, because "the status is
set" and "the state became active" are two different moments:

| Trigger | The capture starts |
|---|---|
| **Every time it is set** (the default) | each time the status is picked — *including* the one the account is already in |
| **Only when it becomes active** | on a change into the status, and when the app opens with the account already in it |

The first one is the button: the agent presses Ready and the capture
starts. It is safe to press it twice — the start script is
**idempotent**, it says "the capture is already running" and does
nothing, so there is never a second capture.

The second one is for the agent who opens the app and is **already**
ready: the capture starts by itself, without anybody pressing anything.

The trigger governs the **start script** only. The **action** always
runs when the status is set — that is M6.13's behaviour and it does not
change: a user who wants to tell the PBX twice presses the button
twice.

### The scripts

`scripts/` holds three PowerShell scripts and a README of its own:

| Script | What it does |
|---|---|
| `start-recording.ps1` | starts the capture, unless it is already running |
| `stop-recording.ps1` | stops the capture, if it is running |
| `recording-status.ps1` | says whether the capture is running (exit code 0 = running) |

They are the user's own command, and the app's hook is the seam to them —
the app does not know what a capture is. The scripts are **ASCII-only**
on purpose: Windows PowerShell 5.1 reads a `.ps1` with no byte-order
mark as the system's own code page, and anything above ASCII comes out
as gibberish.

### Checking that the scripts run (M6.19)

The app throws the **output** of a script away — the status line says
whether it ran and which code it exited with, and that is all. So a
script that wants to be checked has to leave something behind, and
`scripts/dummy-run.ps1` is that script: it starts nothing, writes a
line into `script-runs.log`, and exits with the code it was told to.

```text
2026-11-19 00:31:07  start  pid=17736  exit=0
2026-11-19 00:31:09  stop   pid=22352  exit=0
```

The log proves each thing separately: the start script runs when the
status is set, the stop script runs when the status is **left** and when
the app closes, the trigger decides whether a second `start` line
appears, and an exit code of 3 reaches the status line as *the command
failed: it exited with 3*. The steps are in `scripts/README.md`.

### The ways to say "it is running"

The user asked for a simple marker — a file in the directory — and there
are five ways to do it. The one the scripts use is the **PID file**:

| | How it works | What it costs |
|---|---|---|
| **A — a marker file** | the file's existence *is* the state | the simplest thing there is, and a file left behind by a crash says the capture is running when it is not |
| **B — a PID file** ← *used* | the file holds the PID of the recorder; "running" means that PID is alive and is still ffmpeg | it says **which** process is the capture, so the stop script stops *that* recorder and not some other ffmpeg; a stale file is noticed and cleared |
| **C — the process table** | `tasklist` to look, `taskkill /IM ffmpeg.exe` to stop | nothing to keep and nothing to go stale, but it cannot tell *whose* ffmpeg it is, so it kills every ffmpeg on the machine |
| **D — the window title** | `taskkill /FI "WINDOWTITLE eq screen-rec"` | it targets one process and needs no file, but it is Windows-only and a hidden window has no title to match — which is exactly how a recorder should run |
| **E — a lock directory** | `mkdir` is atomic: the first one to make the directory owns the capture | the classic lock, and the same staleness as the marker file |

The PID file is the one worth the extra file: it is the only one of the
five that both says *which* process is the capture and notices when that
process is gone.

### The file has to survive being killed

The stop script **kills** the recorder — it is in the middle of writing a
file, and a recorder that is asked to stop takes its time. A file that
was killed is only playable if it was written in pieces, so the capture
is a fragmented MP4 with three things said about it:

```text
-movflags +frag_keyframe+empty_moov   the file is written in pieces
-frag_duration 2000000                a piece is closed every two seconds
-flush_packets 1                      the pieces are on the disk as they are written
```

The second and the third are not decoration. Without the fragment
duration a piece is closed at the next **keyframe**, and the keyframe of
x264 is 250 frames away — a capture stopped in the first half-minute has
nothing in it at all. Without the flush the pieces sit in the buffer of
the muxer, and a killed recorder takes the buffer with it: the file is
then a header and nothing else. Both were found by capturing on this
machine and reading the file back.

### The command reaches the shell as it is written

A hook that names a file — `powershell -File "C:\Program Files\…\start.ps1"`,
or a redirect to a path with a space in it — used to lose its quotes:
the command was handed to the shell as an *argument*, and every quote in
it was turned into `\"`. The command now goes to `cmd` as **one line**,
with the user's own quotes left alone.

### The statuses are global, and that has a consequence

The statuses are a state of the **user**, not of one account (M6.14). So
with two accounts on the same list, a status that is changed in one of
them is changed for both — and the stop script runs for the account that
left it. The capture of a user who is ready on one line and paused on
the other stops. That is the model, not a bug in it.

### What M6.17 changed

M6.16 gave every status **two hooks** — one for setting it and one for
leaving it — and a hook was one *kind*: a dial, or a script, or a
query. The user asked for something else, and it is this:

> User sets "Ready" — the softphone sends dial to the server or http, and
> **in the same time** the script for the screen capture runs. When the
> user sets "Pause" or off, the script stops. The user can attach start
> and stop to any status. The app exit should kill the script.

So the hook and the script are **separate things**: one is the app's own
business (the dial that tells the PBX), the other is the user's own
command (the capture), and they run **together** rather than one or the
other. The status now carries the **action**, the **start script** and
the **stop script**, and the trigger governs the start script alone —
the action still runs every time the status is set, which is M6.13's
behaviour.

The general **leave hook** of M6.16 is gone: the stop script is what
runs when the status is left. A settings file written by M6.16 still
opens — its `onEnter` becomes the action (or the start script, if it
was a script) and its `onLeave` becomes the stop script.

### What is proved

* **The action and the capture run together**: the status dials *and*
  the capture starts, in the same call of the button.
* **The stop script runs when the status changes**, and **does not run**
  when the account stays in its status.
* **The capture with the trigger *only when it becomes active*** starts
  on a change into the status and not when the status is set again.
* **The capture with the trigger *every time it is set*** starts each
  time — twice, for two presses of the same status, counted in a file.
* **The capture starts when the app starts**, for an account that is
  already in a status whose trigger is *only when it becomes active*.
* **The capture stops when the app closes.**
* **The settings page has all three**: the action, the start script and
  the stop script.
* **The settings file of M6.14 still opens**: the hook in four flat
  fields is read as the action of the status.
* **The settings file of M6.16 still opens**: its two hooks are read as
  the action and the pair of scripts.
* **A quoted path in a command survives**, and the command reaches the
  file it names.

### The dependency cost: nothing

No new package: the scripts are strings in the settings file and the
scripts themselves are the user's own. `ureq` was already in the tree
for M6.13.

### What is *not* in M6.16

* **The app does not know what a capture is.** There is no "record"
  button and no recorder of its own — the recorder is the user's own
  command, and the script is the seam to it.
* **The scripts do not wait for anything.** A script runs on a thread of
  its own and what it says arrives on the channel (§3); only the closing
  of the app waits, and only for two seconds.
* **The plugin host is still out of scope** (§8): the plugin kind is
  stored and reported as not there yet.

---

## M6.18 — The window is drawn when something happens, and the graphics driver is left alone

*"Why softfone needs 350 mb of ram and cpu consume spikes to 6.5%"*

### The 350 megabytes were the driver's, not the app's

`eframe` draws through **wgpu** by default, and wgpu asks the graphics
driver for Vulkan first. On an AMD or an Intel graphics card that means
the **driver's own shader compiler** is loaded and fed every shader the
window needs — and that compiler wants a few hundred megabytes of its
own before the window has shown anything.

The softphone's own footprint is small: the whole thing without a window
is **28.8 MB** of working set. Everything above that was the driver.

The fix is not to stop using the GPU — it is to use the **light** path.
OpenGL through eframe's `glow` backend draws the same window through the
same driver, without the Vulkan shader compiler:

| Backend | Working set | Private | Threads | First frame |
|---|---|---|---|---|
| wgpu on **Vulkan** (the old default) | 428 MB | 386 MB | 49 | 601 ms |
| wgpu on **Direct3D 12** | 547 MB | 532 MB | 29 | 610 ms |
| wgpu on **Vulkan**, with the wake (below) | 345 MB | 298 MB | 33 | — |
| **eframe's glow (OpenGL)** — the new default | **106 MB** | **90 MB** | **16** | **242–292 ms** |

Measured on this machine (AMD Radeon iGPU, 4 cores, 16 GB), debug build,
the real profile, the app registered with the PBX. The protocol is the
same for every row: the app is started, it is left alone for 45 seconds
so that the registration and the Busy Lamp Field subscriptions are over,
and the next 30 seconds are measured. (The app itself without a window
is **28.8 MB** of working set — everything above that was the driver.)

### The CPU was the window drawing itself ten times a second

egui only draws when something asks it to, and everything that changes in
this app arrives from **outside** egui (§3): the registration, the calls,
the media, the history, the result of a script. So the app asked for a
redraw **every tenth of a second, whether anything had happened or not**
— that was M4.8's "the window now wakes up", and it solved the symptom
(a window that did not update) with the most expensive possible
mechanism.

The right mechanism is a **wake**: the thread that produces an event says
"there is something new", and the window is drawn at once. That is what
`qsoftphone_core::wake::Wake` is — a callback, installed on the first
frame, that the producers call from their own threads:

| | Before | After |
|---|---|---|
| wgpu on Vulkan (the old default) | **6.04 %** of one core | **0.57 %** |
| eframe's glow (OpenGL, the new default) | — the old build had no glow | **1.09 %** |

Same protocol as the table above: 45 seconds of settling, then 30
seconds measured. On this four-core machine 6.04 % of one core is the
1.5 % of the whole processor that the user saw in the task manager.

The idle figure moves a little with the SIP traffic in the measurement
window: a `NOTIFY` from the PBX, a keepalive, a registration refresh.

The poll is still there, and it is now the **safety net** rather than the
mechanism: once a second, for the things that change without saying so (a
lamp, a state another thread wrote). While something is **moving** — the
level meter of the echo test, the new-account form settling into place —
the window is drawn every 30 ms as before.

### The producers that wake the window

| Producer | What wakes it |
|---|---|
| the **call bus** | every call event: an incoming call, an answer, a hangup |
| the **registrar** | every registration state: registering, registered, rejected, failed |
| the **history** | the rows of a search, and a finished call being stored |
| the **media** | the devices of the machine, the test sound, the echo test |
| the **actions** | the result of a script or an HTTP query |
| the **file dialog** | the file the user picked |

One handle, one window: the call bus carries it, and everything else
takes it from there.

### The backend is the user's choice

The settings file says which one is used, and the default is the light
one:

```json
{ "ui": { "renderer": "auto" } }
```

| Setting | What it draws with |
|---|---|
| `auto` (the default) | OpenGL, and wgpu if the machine has no usable OpenGL at all |
| `gl` | OpenGL, through eframe's glow backend |
| `vulkan` | wgpu on Vulkan |
| `dx12` | wgpu on Direct3D 12 |

And for one run, without touching the file:

```powershell
qsoftphone.exe --renderer vulkan
```

The setting is read when the window opens, so a change takes effect at the
next start. A settings file that names a backend this build does not know
falls back to `auto` rather than keeping the app from starting.

### What is proved

* **The first frame points the wake at the window**, and an event on the
  bus wakes it: the call comes in on another thread, and the window is
  drawn at once.
* **The window is drawn fast only while something moves** — thirty
  milliseconds for the level meter, a second for the idle window.
* **The settings file of an older build still opens**: a file with no
  `renderer` in it is read as `auto`.
* **A backend this build does not know falls back to `auto`**, and the
  four names the setting accepts are the four the app uses.
* **The app still works end to end on the light path**: it registers with
  the user's PBX, the Busy Lamp Field subscriptions are accepted, the
  `NOTIFY`s are answered, and the keepalives are answered.

### The dependency cost: four packages

The **wake** costs nothing: it is a callback in the core crate, and every
producer that has to wake the window already had a channel.

The **light backend** costs four package names in the resolved Windows
tree — `egui_glow`, `glutin`, `glutin_egl_sys` and `glutin-winit` — and
the tree went from **317 to 321**. They were in the lock file already, as
the optional dependencies they are; the count that matters is the tree,
which is what is built. `winit` moved from 30.0.1 to 30.0.2, because
`glutin-winit` needs it.

The wgpu tree is still compiled in, so that `vulkan` and `dx12` remain
available as a fallback and as a way out of a machine whose OpenGL is
broken.

### What is *not* in M6.18

* **The window is not drawn in the background.** It is drawn when
  something happens, and once a second besides; it is not a game loop.
* **The log is still as loud as the user asked for.** `rsipstack` writes
  every SIP packet out in full at `info`, and the day's log grows by
  hundreds of kilobytes while the app is registered. The level is the
  user's setting (`logging.level`), and `warn` is quieter.

---

## M6.20 — The status the app starts from

*"I suppose we need to add default state to reset when shutdown. Like
switch in statuses — default status after restore."*

### The problem

A softphone that is left in a status is left in it: an account that was
**Offline** at ten past six is still **Offline** at nine the next
morning, and the agent has to remember to put it back. The status is
the state of the *user*, and the state of the user at the end of the
day is not the state the user wants to start the next one in.

### The switch

In **Settings → STATUSES** there is now a **Default status after
restore** — a list of the user's own statuses, plus *Keep the status of
each account*, which is what it does when nothing is chosen.

| | |
|---|---|
| **Keep the status of each account** | the app starts the next morning where the evening left it — the old behaviour |
| **Ready** (or any other status) | every account is put back into that status when the app closes, and the next start begins there |

### The reset is silent

Two things run when the app closes, and they are not the same thing:

| | Runs? |
|---|---|
| the **stop script** of the status that is being left | **yes** — the capture has to stop before the process goes |
| the **action** of the status the account is put back into | **no** — the app is closing; the PBX is not told anything |
| the **start script** of the status the account is put back into | **no** — a capture that starts on the way out is a capture nobody asked for |

So the reset writes the status into the database and nothing else: the
next start reads it from there, and the capture of the new status
starts then — by the trigger, like any other.

### What is proved

* **The accounts go back into the chosen status when the app closes**,
  and the status is in the database as well, so the next start sees it.
* **The reset does not start the capture**: the stop script of the
  status that is left runs, and the start script of the status the
  account is put back into does not.
* **Without a chosen status, every account keeps its own.**
* **The settings file of an older build still opens**: a file with no
  `restoreStatus` in it is read as *keep the status of each account*.
* **A status that is not there any more is no restore status** — the app
  does not fall back to some other status behind the user's back.

### The dependency cost: nothing

The setting is a field in the settings file, and the reset is a write to
the database the app already has open.

---

## M6.21 — The examples are 101, not 666

*"Please cleanup all 666 with UI examples and replace it to 101."*

### What was changed

The placeholder number in the examples — the number the **Online** status
dials, the number the hint in the dialer shows, the number in the
settings file of the README — was `666` everywhere. It is `101` now.

| | Before | After |
|---|---|---|
| the **Online** status of the built-in list | dials `666` | dials `101` |
| the hint in the number field | `666` | `101` |
| the dial action in the settings file | `"actionValue": "666"` | `"actionValue": "101"` |
| the example in the docs | `sip:666@example.com` | `sip:101@example.com` |

Thirty-five places: the README, the settings page, the status model and
the URI test.

### What was **not** changed, and why

| | Why it stays |
|---|---|
| `6661`, `6662`, `6663`, `6666` | these are **peer numbers** in the call examples — a customer number, not a placeholder. `6666` is the customer in the DID example and the caller in the history, and changing them would change what the examples say |
| **RFC 6665** | that is a standard number, not a number in an example |
| **`555`** | a second placeholder family — "Pause dials 555". It is the same kind of placeholder as the `666` was, and it is still there. The user was asked about it and the answer is not in yet; changing a number in the **quoted** feature request of M6.14 would falsify the quote |

### The dependency cost: nothing

A number in a string.

---

## M6.22 — The calls answer themselves

*"New feature. Auto answer — with timer, with sip header, unconditional.
System wide or per account (I prefer system one)."*

### The three parts of the setting

**Settings → AUTO ANSWER**, one switch for the whole application — the
user asked for the system-wide one, and a switch that is on one account
and off on another is a switch nobody can remember.

| | What it does |
|---|---|
| **Answer incoming calls by themselves** | the switch. Off, every call rings until somebody picks it up |
| **Answer after N seconds** | the timer. `0` = the caller does not hear a ringtone at all; anything else is the number of seconds the caller waits — the way a PBX's *answer after* works |
| **Only when the INVITE carries the header** | the condition. Empty = **unconditional**: every call is answered. With a name = only an INVITE that carries it is answered |
| **with the value** | the value the header has to have. Empty = any value will do: the header has to be **there**, and that is all |

The header name is matched without regard to case — a header is a
header, `X-Auto-Answer` and `x-auto-answer` are the same header — and so
is the value.

### The answer is the same answer

The auto answer calls the **same function** the Answer button calls:
`answer_call` — the media session, the SDP that answers the offer
(RFC 3264 §6), and the `200 OK` with the NAT-aware Contact. There is no
second, simpler answer: a call answered by itself is a call that was
answered.

And it is made **only if the call is still ringing**. The user may have
answered it, or declined it, in the meantime, and a call that is
answered twice is a call that is broken.

### Where the work happens

The timer runs on the runtime, not on the interface thread (§3):

```
the INVITE arrives
  → the 180 Ringing goes out right away (§5.4)
  → the call is published to the interface
  → the timer task starts on the runtime
  → the delay passes
  → the dialog is still Early?
      no  → the user got there first: nothing happens
      yes → answer_call: the media, the SDP, the 200 OK
```

### The setting is global, and it is pushed at once

The settings live in the **session registry**, and every account's
session holds the same handle — the same way the media settings are
global. The app writes the setting into the registry **now**, not at the
next start: a switch the user turns on and forgets about is a switch
that works from tomorrow.

### What is proved

* **The header decides**: an INVITE that carries `X-Auto-Answer` is
  answered by itself; an INVITE that does not is not. Checked over a
  real UDP socket, against the real stack: the answer that comes back
  is a `180 Ringing` and then a `200 OK` with an SDP in it.
* **An unconditional auto answer answers a call without any header.**
* **An auto answer that is off keeps the call ringing**, whatever the
  INVITE carries.
* **The timer is the delay the user asked for**, and zero means *at
  once*.
* **A call that is no longer ringing is not answered by itself** — the
  user answered it first, or declined it.
* **The switch reaches the call layer**, and the settings file is
  written: a switch that is forgotten when the app closes is a switch
  that is off again tomorrow morning.

### The dependency cost: nothing

A field in the settings file, a task on the runtime, and the answer the
button already makes.

---

## M6.23 — The other line waits

*"Lets add Hold feature to the call. If user answered or start dial other
line became hold with blinking notification."*

### A hold is a re-INVITE

A hold is not a flag in the interface: it is a **re-INVITE** whose SDP
says `a=sendonly` (RFC 3264 §5) — *I will send, I will not receive*. The
peer answers `a=recvonly` and stops sending, so the far end goes quiet.
The hold comes off with the same re-INVITE, back to `a=sendrecv`.

The re-offer names **one** format: the one that was negotiated, with the
**payload type** that was negotiated. A hold must not change the codec
under the call — a peer may put G.711 on a dynamic payload type of its
own, and an offer that named the codec's own default would ask for a
different stream than the one that is running.

### The hold is not a mute

The media plane has a **hold** of its own, beside the two mute flags:

| | The microphone | The speaker |
|---|---|---|
| **muted** by the user | silence | silence |
| **on hold** | silence | silence |

The effective silence is the mute *or* the hold. So a user who muted the
microphone before the hold gets it back when the call comes off it, and a
hold that is taken off does not unmute a microphone the user muted on
purpose. The RTP stream keeps running either way: a peer that sees the
stream stop tears the call down.

### The other line goes on hold

The call the user is talking to is the one that is up; the other line of
the same account waits:

* the user **answers** a call → the other line goes on hold,
* the user **dials** → the other line goes on hold,
* a call that is answered **by itself** (M6.22) does the same.

The rule is the **event**, not the button: a call is answered when the
peer says so, and whatever answered it — the user, the auto answer, the
PBX — the other line waits.

The row of the held call says **on hold** and **blinks**. The blink is
the notification: a row that says *on hold* in the same grey as
everything else is a row nobody sees. The window is drawn every 120 ms
while a call is on hold, so the blink moves.

There is a **Hold** button on the call that is up and a **Resume** button
on the call that is waiting, so a call can be put on hold by hand and
taken off again.

### What is proved

* **The re-INVITE says `a=sendonly`**, and it names the format that was
  negotiated — the same `a=rtpmap:8 PCMA/8000` the call was set up with.
  Checked over a real UDP socket, against the real stack: the peer
  receives the re-INVITE, and the hold comes off with `a=sendrecv`.
* **The events arrive** — `CallOnHold` and `CallResumed` — so the row can
  say *on hold* and the blink can start.
* **The other line is the one that goes on hold**: the call of the same
  account that is up, and not the call that was answered.
* **The row blinks**, and the window is drawn often enough for the blink
  to move.
* **A call on hold offers the way back** — *Resume*, and not a second
  *Hold*.

### The dependency cost: nothing

A re-INVITE the stack already makes, one flag in the media plane, and one
column in the call list.

---

## M6.24 — The call is picked up

*"New feature - pickup the call. If some of blf is in ringing state -
softphone dials prefix described in the account settings like **104 where
104 is blf number. Might be in yealink style in watched extensions."*

### The lamp picks the call up

> **M6.29 replaced this.** The pickup is made by a **press** on the lamp
> now, and not by the app on its own: the app never dials a call the user
> did not ask for. The number, the prefix and the lamp are all as they are
> described below — what changed is *who* presses the button.

A **watched extension** that starts ringing is a call to pick up. The app
dials the pickup number — the **prefix** the account has, and the
extension — and the PBX hands the call over instead of letting it ring
at a desk that cannot answer it.

This is the Yealink's way: `**` and `104` make `**104`, and that is what
the PBX reads as *pick up the call that is ringing on 104*.

The prefix lives in the **watched extensions** block of the account —
with the lamps it belongs to — and it is **per account**: the prefix is
a feature code of the server this account is registered with, and `**` on
one PBX means nothing on another.

**Empty = the pickup is off.** A softphone that answers other people's
calls on its own is a softphone nobody leaves running.

### Once per ring

The lamp says *ringing* over and over — every `NOTIFY` that mentions
the dialog says so again. A pickup that repeated would put the call
through twice, and the second one would find no call to pick up: the
user would hear the PBX say so.

So the app remembers what each lamp said and acts on the **change**:
*not ringing → ringing* is a call to pick up, and *ringing → ringing* is
nothing at all. The extension has to go free and ring again before there
is a second pickup.

**M6.25 widened this**: the pickup is made on any *call* the extension
starts, not only on a ringing one — because a PBX does not always say
*ringing*.

The **first** look at a lamp counts as a change too: a lamp that is
already ringing when the app starts is picked up as well. The rule the
user asked for is the state of the lamp — *ringing means the call is
picked up* — and a call that was already ringing when the app opened is
still a call that is ringing.

### Where the work happens

The `NOTIFY` that changes a lamp arrives on the session's own endpoint:
it is not a call event and it does not come down the app's channel. The
app looks at the lamps every frame — at most a second apart, the idle
poll — and the pickup goes out with the rest of the calls: the INVITE is
a task on the runtime, and the interface thread does not wait for it
(§3).

### What is proved

* **The pickup number is the prefix and the extension** — `**` and `104`
  make `**104`, and nothing else is dialled.
* **A lamp that starts ringing picks the call up**: the app dials
  `**105` when the watched extension `105` starts ringing.
* **It happens once per ring**: a lamp that is still ringing does not
  pick the call up again, and the extension has to go free and ring
  again before there is a second pickup.
* **An account without a prefix picks nothing up** — the feature is off
  until the user says which feature code the server uses.
* **The prefix is saved with the account** and comes back out of the
  database: a prefix that is forgotten when the app closes is a prefix
  that is off again tomorrow morning.

### The dependency cost: nothing

A column in the accounts table, a field in the account model, and one
number that is dialled.

---

## M6.25 — The pickup, just in case

*"Pickup code wasn't sent on ringing pickup. It is dial just in case
(let's be oriented to asterisk/freeswitch)."*

### Why the pickup did not go out

The pickup was made when the lamp said **ringing**, and the lamp never
said it. A PBX does not always use that word.

Asterisk's own source says what it sends
(`ast_sip_presence_exten_state_to_str`, Asterisk 22.8):

| the extension is | the `<state>` says |
|---|---|
| ringing | `early` |
| ringing **and already in use** | `confirmed` — unless `notify_early_inuse_ringing` is on |
| in use, busy, on hold | `confirmed` |
| free, or not there | `terminated` |

So on a stock server an extension that is **ringing while it is already
talking** is reported as `confirmed` — which is the word for *busy*. The
lamp said *busy*, the pickup waited for *ringing*, and the code was
never dialled. That is the whole reason.

### The pickup is made on any call, just in case

> **M6.29 replaced this.** The lamp that says *busy* is **not** a call to
> pick up any more: a directed pickup would take a colleague's call away
> from them, so a press on a *busy* lamp calls the extension as it always
> did. Only a lamp that says **ringing** is taken over — and only when the
> user presses it.

The pickup is now made when a watched extension **starts a call** — and
"a call" is a lamp that says *ringing* **or** *busy*. A lamp that goes
from ringing to busy is the same call, so the pickup is made **once** per
call, and the extension has to go free before there is another one.

The cost of the wider rule is one dial that the PBX answers with *there
is no call to pick up* when the extension really is busy. The cost of
the narrow rule is a call that rings at a desk nobody is at.

### The words of both PBXs are read

The reader knew the RFC's five words and nothing else, so a FreeSWITCH
lamp said *free* about an extension that was **seated** at its desk. It
knows them now:

| the document says | it means |
|---|---|
| `trying`, `proceeding`, `early` | the call is up and not answered |
| `ringing` | the same — FreeSWITCH's word |
| `confirmed` | the call is answered |
| `seated` | the same — FreeSWITCH's word |
| `hold`, `onhold` | the call is on hold, which is still a call |
| `terminated` | the call is over |
| `idle` | the same — FreeSWITCH's word |

### What the server can do as well

`notify_early_inuse_ringing=yes` on the **endpoint** makes Asterisk send
`early` for an extension that is ringing while it is in use — then the
lamp says *ringing* and the pickup is made on the ringing state alone.
The app cannot change the server, so it does not wait for it.

### What is proved

* **A lamp that starts ringing picks the call up**: the app dials
  `**105` when the watched extension `105` starts ringing.
* **A lamp that starts a call picks the call up** — the `confirmed`
  case, the one Asterisk sends for a call that is ringing while the
  extension is in use. This is the case that did not work.
* **It happens once per call**: ringing, then busy, is one call and one
  pickup.
* **FreeSWITCH's words are read**: `ringing` says *ringing* and
  `seated` says *busy*.

### The dependency cost: nothing

Two words in a `match` and one `is_in_call`.

---

## M6.26 — The call comes back when the line is pressed

*"Can we add feature to return call from hold just pressing on the
line."*

### The line is the button

A call that is on hold is a **button**: pressing its row takes it off
the hold — the same re-INVITE that puts it there, with `a=sendrecv`
this time. The row already said *on hold* and offered **Resume**; now
the line itself is the way back, and a line that waits is a line the
user picks.

The **other** line waits for it, the way it does when a call is
answered (M6.23): the call the user takes is the one that is talking
to, and two lines that talk at once is a call nobody can follow.

The row keeps saying *on hold* until the peer says it is talking again:
the state is the peer's news, and the app does not paint a state the
peer has not confirmed.

### What is proved

* **Pressing the line of a held call asks for the resume** — the app
  says it is resuming that call, and names it.
* **The other line waits**: the call the user was talking to goes on
  hold, the same rule as answering a call.
* **The held call is no longer held** as far as the app is concerned.

### The dependency cost: nothing

A click that was already there, and the resume that was already there.

---

## M6.27 — The server's answer is on the screen

*"But needs to show error recieved from server."*

### "Ready." was a lie

Every finished call put **Ready.** in the status line — a call that the
server had just refused with `404 Not Found` ended with the same word as a
call that was hung up politely. The user was left with a softphone that
looked fine and a PBX that had said no, and nothing in between.

The status line now says **what the server said**:

| what happened | what the status line says |
|---|---|
| the call was hung up | `Ready.` |
| the pickup code does not exist | `The call to *8105 failed: 404 Not Found.` |
| the extension was busy | `The call to 105 failed: 486 Busy Here.` |
| the transfer was declined | `The call to 105 failed: 603 Decline.` |

The words are the **server's own**: the code and the reason that came with
it, in the order the server wrote them. The app does not translate `404` into
"no such number" — the user reads the same words the PBX logs, and the
number that was dialled is named, because `*8105` and `*8104` are two
different mistakes.

The direction is right too: a call that came **from** somebody says *from*,
not *to*.

The reason often carries the code with it — the server's own words are
`404 Not Found` — and saying it twice is noise, so the reason is used as it
is when it already names the code.

### A call that ended the ordinary way says nothing

A call that was hung up is not news. The status line goes back to *Ready.*
— a status line that always has something to say is a status line nobody
reads.

### What is proved

* **A refused call says the code and the reason** — `404` and
  `404 Not Found` are both on the screen, and so is the number that was
  dialled.
* **An incoming refusal says where the call came from** — *from alice*,
  not *to alice*.
* **A call that ended the ordinary way says nothing** — the status line
  goes back to `Ready.`, and it does not stay on *Hanging up…* for ever.

### The dependency cost: nothing

One function that reads the code the event already carries.

---

## M6.28 — The app stops chasing its own calls

*"\*8 actually sends but after it sends again 105. But needs to … stop
trying."*

### What the live system was doing

> **M6.29 changed the shape of this.** The pickup is made by a **press**
> on the lamp now, so there is nothing to stop the app from repeating
> itself: the user presses, and the press is answered. The two rules
> that are still here are the two about the app's **own** calls — its own
> extension, and a call it is already in — and they are asked when the
> lamp is **pressed**.

The user's own database says what happened, call after call:

| the app dialled | the server said |
|---|---|
| `*8105` | `404 Not Found` |
| `*8104` | `404 Not Found` |
| `105` | `200 OK` / `486 Busy Here` — the user's own calls |

Three things are wrong with that, and none of them is the PBX.

**The app picked up its own extension.** The account watches `105` **and
`104`** — itself. The lamp for `104` is the app's own lamp, and a pickup
that follows it is the app picking up its own call: `*8104`, answered with
`404 Not Found` by a server that has no idea what `*8104` means.

**The app picked up a call it was already in.** The lamp for `105` is busy
because the app is talking to `105`. The pickup follows the lamp, and the
lamp says *busy* — so the app dialled `*8105` for a call it was already in.

**The app kept asking.** Every refusal was answered with a dial, and the
answer was invisible. The user saw a softphone that was busy for no reason.

### The three rules

| the app may pick a lamp up | the rule |
|---|---|
| **not** its own extension | the extension is the account's own number — the lamp is talking about the app's own calls |
| **not** a call it is already in | the app has a call up to that extension, or to its pickup number |
| **once per number** after a refusal | the server said no to `*8105`; saying it again says it again |

The first two are about the app's own calls, and they are checked **before**
the pickup goes out — not after the server has said no.

### Busy is tried once, ringing is tried again

The two cases are not the same, and the difference matters:

* a lamp that says **busy** is the *just in case* case (M6.25): the server
  may not even know what the number is. The pickup is tried **once per
  number** — the app believes the server, and does not ask again for the
  same number;
* a lamp that says **ringing** is a call to take over, and the server may
  have been **fixed** since the last attempt. The pickup is tried again at
  the next ring.

The refusal is remembered **per number**, not per lamp: a refused `*8105`
says nothing about `*8106`, and a pickup prefix that has been changed since
is a different number with a different answer.

The memory is the app's own and lasts as long as it runs: **closing and
reopening the app forgets it**, and so is the way to try the same number
again after the server has been fixed. A lamp that says *ringing* does not
need that — it is tried again at the next ring anyway.

### What is proved

* **The app never picks up its own extension** — the account's own number
  is not a call to pick up.
* **The app never picks up a call it is already in** — the lamp that is
  busy because the app is talking to it is left alone.
* **A refused pickup is not sent again** — the server's `404` ends the
  trying for that number.
* **A ringing lamp is picked up again after a refusal** — a server that was
  fixed since the last attempt gets another chance at the next ring.
* **A changed prefix is tried again** — the refusal was about the number,
  not about the lamp.

### The dependency cost: nothing

Two maps and two comparisons.

---

## M6.29 — The pickup is a press, not a habit

*"I dont need auto pickup the call. If user click BLF in ringing state user
avail to pickup. Now any call in ringing state goes to send auto pickup
code."*

### The app was dialling calls nobody asked for

M6.24 made the pickup **automatic**: a watched extension that started
ringing made the app dial the pickup number by itself. M6.25 widened it to
*any* call a watched extension started, and M6.28 stopped the app from
chasing its own calls — but the shape was wrong the whole time. The app
picked up calls **on its own**, and the user had no say in it.

A softphone that answers other people's calls without being asked is a
softphone nobody leaves running.

So the pickup is made by a **press on the lamp** — the Yealink's way, and
the way a person takes a call over at somebody else's desk.

### What the lamp does when it is pressed

| the lamp says | the press dials |
|---|---|
| **ringing** | the **pickup number** — the prefix and the extension |
| **busy** | the extension, as it always did |
| **free** | the extension, as it always did |

**A busy lamp is not a call to take over.** A directed pickup takes the
call *away* from the colleague who is in it — that is what a *directed*
pickup is for, and it is the user's decision, not the app's. So only a
lamp that says **ringing** is taken over.

This is the one place where the M6.25 "just in case" rule gave way: a PBX
that reports a call ringing *while the extension is in use* as *busy* — and
Asterisk 22.8 does exactly that — will show a **busy** lamp for a call that
is ringing, and a press on it calls the extension instead of taking the
call over. The server is the one that hides it, and the server is the one
that has to say `early`: `notify_early_inuse_ringing=yes` on the
**endpoint**.

### The app's own calls are still left alone

Two rules survive from M6.28, and they are asked when the lamp is pressed:

* **not your own extension** — an account that watches itself is an
  accident, and the lamp is then talking about the app's own calls;
* **not a call you are already in** — the lamp is busy because the app is
  talking to it, and picking it up would be picking up the app's own call.

A press that either of these refuses falls back to the plain call: the
lamp is a button, and a button that does nothing is worse than one that
does the smaller thing.

### The error is still on the screen

M6.27 stands: the press that the server refuses says what the server said
— `The call to *8105 failed: 404 Not Found.` — and the user decides what
to do about it. There is no automatic retry to stop any more, and nothing
is remembered between the press and the answer.

### What is proved

* **A lamp that starts ringing does nothing on its own** — the app does
  not dial a call the user did not ask for.
* **Pressing a ringing lamp picks the call up** — the press dials the
  pickup number, `*8` and `105` make `*8105`.
* **Pressing a free lamp calls the extension** — the speed dial is what it
  was.
* **Pressing a busy lamp calls the extension** — a colleague's call is not
  taken away from them.
* **Without a prefix there is no pickup** — the press calls the extension.
* **Your own extension is not picked up** and **a call you are already in
  is not picked up** — both fall back to the plain call.

### The dependency cost: nothing

A click that was already there, and the number that was already computed.

---

## M6.30 — The softphone lives in the tray

*"Inbound call started to play ring only if user has softphone active. I
would like to be able to keep it in tray and recieve the calls. Poping up
some window with call action or whole softphone."*

### The window is not the app

The app **was** the window: close the window and the app ended, and the
calls ended with it. A softphone that has to be in front of the user to
receive a call is a softphone that misses calls.

The app now has a **tray icon** — its home in the notification area — and
the window can be put away while the app carries on:

* it stays **registered** with the server;
* the **lamps** keep their state;
* the **calls** still come in, and the **ringtone** still plays.

### The close button hides the window

The X button does not end the app: the window goes to the tray and the
app keeps working. An app that hides itself has to say where it went,
and the tray icon does:

* a **click** on the icon brings the window back;
* the menu has **Show**, **Hide** and **Quit**.

**Without a tray the close ends the app**, the way it always did: there
is nowhere to hide to, and an app that hides itself and cannot be found
again is worse than one that quits. The icon is made when the app starts,
and a system that will not make one is a system where the app says so in
the log and carries on.

### A call brings the window back

A call that comes in while the app is in the tray **brings the window
back**, in front of everything else: a softphone that rings in the
notification area is a call nobody hears.

This is the *whole softphone* coming back, which is one of the two
answers the user gave. The other — a small window with **Answer** and
**Decline** in it, so that the main window can stay in the tray — is the
next milestone.

### The icon says what the app is doing

The icon is a **lamp** with a handset on it — the app's own idea of a
lamp, because the Busy Lamp Field is what this app is about — and its
colour says what the app is doing:

| the icon | what it means |
|---|---|
| grey | the app is not registered |
| green | the app is registered, and there is nothing to say |
| amber | a call is waiting to be answered |

### What is proved

* **The close button puts the app in the tray**: the close is cancelled,
  the window is hidden, and the app is still there.
* **Without a tray the close ends the app**: there is nowhere to hide
  to, and the app is not left unreachable.
* **A call that comes in brings the window back**: the app asks for the
  window, and the window is visible again.
* **The icon says what the app is doing**: grey, green and amber.

> **M6.31 corrects this milestone.** The three claims above are what
> M6.30 was *meant* to be true; two of them were not true yet, and the
> reason was in the frame: everything the app does while it is in the
> tray was done inside the **drawing**, and eframe does not draw a
> window that nobody can see. M6.31 moves it into the app's **logic**
> and reads the tray's events from a queue of the app's own. See
> [M6.31](#m631--the-tray-that-listens).

### The dependency cost: three packages

`tray-icon` is the cross-platform tray. On Windows it is the shell's own
`Shell_NotifyIcon`, and it needs only `windows-sys`, which is **already
in the tree** through winit. The menu is `muda`, and the
`common-controls-v6` feature is the Windows backend of it — without it
there is no menu on Windows at all.

The Windows tree grew by **three package names** — 321 → 324:
`tray-icon`, `muda` and `keyboard-types` (muda's one new crate).
`crossbeam-channel`, `crossbeam-utils` and `dpi` were already in the
tree.

The **default features are off** on purpose. They are the Linux tray
(`libappindicator`, and with it `gtk`) and `libxdo`, and this build does
not pull GTK into the tree — the same reason `rfd` uses the portal
backend. So the tray is a **Windows and macOS** feature here: on Linux
the icon cannot be made, the app says so in the log, and the close
button ends the app as it always did. The Linux tree grows by `muda` and
`keyboard-types` and not by the GTK subtree.

The version is 0.24 and not 0.25 on purpose: 0.25 declares
`rust-version = "1.90"`, which would raise the workspace's floor from
1.85 for a tray icon. 0.24.2 declares 1.73 and brings the same crates.

---

## M6.31 — The tray that listens

*"Not working. No poping on call. Tray shows but with gray show. hide and
quit do nothing."*

M6.30 put the app in the tray. It did not **work** there, and there were
two reasons — both of them in the same place, and neither of them
visible in the code.

### The first: the tray's events were thrown away

`muda` and `tray-icon` each have **one** handler for the whole process,
and each of them says this about it:

> This will not receive any events if `set_event_handler` has been called
> with a `Some` value.

The handler and the channel are **alternatives, not a pair**. The M6.30
code installed a handler — the app's *wake*, so that the window would
hear about a click — and then read the events from the **channel**. The
handler had just switched that channel off.

So every click and every menu choice went into the handler, the handler
woke the window, and the window read an empty channel. The icon was
there, the menu was there, and **Show**, **Hide** and **Quit** did
nothing at all.

The handler now does **both** jobs: it puts the action in a queue and it
wakes the window. The queue is the app's own — a global one, because the
handler is global — and the app reads the action from there.

### The second: the hidden window never ticked

This is the one that explains *no popping on call* and *a grey icon*.

eframe 0.37 splits the work of a frame in two:

* `App::logic` — what the app **thinks**;
* `App::ui` — what the app **draws**.

And a window that is **hidden** is given the first and not the second:

> A hidden window is not painted, since nothing would be shown.

The M6.30 code drained every channel, handled the tray and painted the
icon **inside `App::ui`** — inside the drawing. So a window that was in
the tray was a window that was not drawn, and an app that was not drawn
was an app that:

* never heard about the call that came in — the event sat on the
  channel, and nobody was there to read it;
* never repainted the icon — so the icon stayed **grey** while the app
  was in the tray, whatever the app was doing;
* never heard the tray — the click went into the queue, and the queue
  was read by the drawing.

Everything that has to happen while the app is out of sight now happens
in `App::logic` — the events are drained, the lamps keep their state,
the icon says what the app is doing, and a call that comes in asks for
the window back. The drawing is what is left for the drawing.

### What is proved, and how

* **The window comes back when a call comes in.** Measured on the real
  app: the window was hidden (`visible after close: False`, the process
  alive), a real SIP `INVITE` went to the app's own UDP socket, the app
  answered `100 Trying`, and the window came back (`visible after the
  call: True`). The log says it in two lines: `the window is going to
  the tray` and, three seconds later, `the window is coming back`.
* **The icon is the colour it says it is.** The pixels of the icon in
  the notification area were read off the screen: `58,160,108` — the
  green of *ready* — and the tooltip read `qsoftphone — ready`.
* **Show, Hide and Quit all do what they say.** The user's own clicks
  on the tray, in the log: `action=Show` → `the window is coming back`;
  `action=Hide` → `the window is going to the tray`; `action=Quit` →
  `qsoftphone-rs exited cleanly`.
* **A call brings the window back while the window is not drawn.** The
  test drives the app the way eframe drives a hidden window: the logic
  and no picture. The window comes back.

### The dependency cost: nothing

No new package: the fix is a queue of the app's own, a move of the
draining from the drawing to the thinking, and a log line.

---

## M6.32 — The call bar

*"That would be fine to have call information in the tray and poping window.
If answer was clicked main screen also appers."*

The app lives in the tray, and M6.31 made the tray **work** — the events
are read, the icon says what the app is doing. But a call that comes in
still brought the **whole window** back, which is the one thing a softphone
in the notification area should not do: a window that takes over the screen
is a window the user did not ask for.

The call is now said in a **window of its own** — a short bar in the corner
of the screen, with the caller, the number, the account, and **Answer** and
**Decline**. Answering brings the main window up, because that is where the
talk happens. Declining leaves the app in the tray, where it was.

The variant was chosen with the user: **a small bar with Answer and
Decline**, in the **bottom right above the tray**, and it **may take the
focus**. The third button — the **✕** — is ours: it takes the bar off the
screen and lets the call keep ringing, and the bar does **not** come back
for that call. A bar that keeps coming back is a bar nobody can get rid of.

### The bar is a window of its own

It is an egui **child viewport**: a native window of its own, owned by the
app's window. Three things about that are worth knowing, and all three were
read out of the egui and eframe sources before the first line was written:

* the window has to **exist** before it can be shown, and a window is only
  made when the app draws a frame — so the bar's viewport is asked for from
  the first frame, with the window **hidden**, and the bar is only *shown*
  when a call comes in;
* a viewport that is not asked for again is **thrown away** — so the bar is
  asked for in **every** frame, visible or not;
* a hidden window is given the app's *logic* and no picture — so the bar is
  shown and hidden by a **command**, because a command is the one thing that
  reaches a window while nothing is being drawn.

That last one is why the bar's window is asked for in `App::logic` and not
in the drawing: the app's window is hidden exactly when the bar is needed.

### The window does not come back for a call any more

M6.30 and M6.31 brought the window back when a call came in. That is
reversed: the call opens the **bar**, and the window comes back when the
call is **answered**. The tray's icon still turns amber, the ringtone still
plays, and the tray's **tooltip** now says **who** is calling:

```
qsoftphone — Alice (6666)
```

The bar only appears when the app's window is **hidden** — M6.33 widened that
to a **minimized** window as well, which is a different thing and was a hole
of its own. When the window is on the screen, the call page says who is
calling already — two windows saying the same thing is one window too many.

### What is proved, and how

* **The bar appears, in the corner, while the window stays in the tray.**
  Measured on the real app: the window was hidden (a `WM_CLOSE`), a real
  SIP `INVITE` went to the app's own UDP socket, and the bar's own window
  came up at `1488,775 — 1901,1000` on a 1920×1080 screen — the bottom
  right, above the tray — while the app's own window stayed `visible=False`.
  The log says it: `the call bar is on the screen caller=6666`.
* **The bar says who is calling.** The bar's window was read off the
  screen: *Incoming call*, the caller, the number, the account the call is
  on, and the green **Answer** and red **Decline**.
* **Answering brings the main window back.** The user's own click, in the
  log: `the call bar was used action=Answer` and, a moment later, `the
  window is coming back`.
* **The whole chain, in the log, on the real app.** The window is hidden,
  the call comes in, and the log says it in order:
  `the window is going to the tray` → `the tray tooltip says tooltip=qsoftphone
  — 6666` → `the tray says state=Calling` → `the call bar is on the screen
  caller=6666` → `the sound is playing sound=Ringtone` → `the call bar was
  used action=Answer` → `the window is coming back`.
* **The tray's tooltip names the caller.** The tooltip is the one thing
  about the tray that cannot be seen without hovering, so it is said out
  loud in the log: `the tray tooltip says tooltip=qsoftphone — 6666`, right
  beside `the tray says state=Calling`. Read off the screen, the icon's
  own accessible name carries the tooltip too: `qsoftphone qsoftphone —
  ready` when there is nothing to say.
* **The bar opens even when the window is not drawn.** The test drives the
  app the way eframe drives a hidden window: the logic and no picture. The
  bar still opens, and the command that puts it on the screen is still
  sent.
* **A call the user ignored does not get the bar again.** The **✕** takes
  the bar away, and it stays away while that call is ringing.

### The dependency cost: nothing

No new package: the bar is egui's own child viewport, and the actions it
sends travel on a channel of the app's own. The dependency tree is **324
packages**, the same as M6.31.

---

## M6.33 — The tray click and the minimized window

*"if you click tray icon with left key that rises context menu and rise main
window without posibility to do something with fleacking"*
*"Is it possible to rise call popup if softfon is minmized?"*

Two things were wrong with the tray, and both of them were found by using
it. One is the click; the other is the call bar, which M6.32 put in the
right place for the app in the tray and left a hole for the app that is
merely minimized.

### The left click raised the menu and the window

The tray icon had **two** meanings on one button, and they fought.

`tray-icon` shows its menu on the **left** click by default — that is
`menu_on_left_click`, and it is `true` out of the box. The app was also
treating the same left click as *"show me the window"*. So one click
raised the menu **and** the window, and the window — 1393×922 pixels —
came up over a menu that is 149×84. The menu was not hard to use; it was
impossible to use, because the click that was meant for it had already
been spent on the window.

The two meanings are now on two buttons:

| Click | What it does |
|---|---|
| **left** | the window comes back — and nothing else comes up |
| **right** | the menu: **Show**, **Hide**, **Quit** |

The right click is the menu's because the crate's `menu_on_right_click`
is `true` by default and was never turned off. The left click gave the
menu up on purpose: `with_menu_on_left_click(false)`.

Nothing else moved. **Show**, **Hide** and **Quit** are the same three
items, and the window still comes back when the menu says **Show** — the
menu is not the only way to the window any more, but it is still a way.

### The call bar did not come up for a minimized window

M6.32 opened the bar when the app's window was **hidden** — the app in
the notification area, nothing on the screen at all. A **minimized**
window is a different thing: the window is still there, on the taskbar,
and a call that came in said nothing at all. The bar was the one thing
that was supposed to say it, and it said nothing.

The bar now opens when the window is out of the way in **either** way —
hidden or minimized:

```rust
fn window_is_away(&self, ctx: &egui::Context) -> bool {
    self.hidden || ctx.input(|input| input.viewport().minimized).unwrap_or(false)
}
```

Where the flag comes from was read out of the sources before it was used.
eframe asks winit for the window's state **every frame**
(`egui_winit::update_viewport_info`), winit answers with `IsIconic(hwnd)`,
and the answer travels into egui as `ViewportInfo::minimized` in
`RawInput::viewports`. The app's **logic** half reads it — the half that
runs while the window is out of the way, which is the half that has to
know.

Answering the call in the bar brings the window back **and un-minimizes
it**: `show_the_window` sends `Visible(true)`, `Minimized(false)` and
`Focus`.

### What is proved, and how

* **The left click brings the window back, and no menu comes with it.**
  Measured on the real app: the window was hidden (a `WM_CLOSE`), and the
  message the shell sends on a click — `WM_USER_TRAYICON` with
  `WM_LBUTTONUP`, sent to the tray's own window — was delivered. The log
  says `the tray asked for something action=Show` and then `the window is
  coming back`, and **no menu window was on the screen** (`menus=0`).
* **The right click opens the menu, and the window stays where it is.**
  The same message with `WM_RBUTTONUP`: a menu window came up at the
  cursor — 149×84 at `1500,816` — and the app's window stayed hidden.
  Read off the screen, the menu is **Show**, **Hide**, **Quit**.
* **A call opens the bar while the window is minimized.** The window was
  minimized for real (`ShowWindow(hwnd, 6)`, `IsIconic` true), a real SIP
  `INVITE` went to the app's own UDP socket, and the bar's own window came
  up at `1488,803 — 1901,1001` — bottom right, above the tray — with
  `visible=True`, while the app's own window was `minimized=True`. Read
  off the screen: *Incoming call*, the caller, the number, the account,
  and the green **Answer** and red **Decline**.
* **Answering in the bar brings the window back and un-minimizes it.** The
  log: `the call bar was used action=Answer` → `the window is coming
  back`, and the window was then `visible=True minimized=False`.
* **The two rules, in the tests.** `a_left_click_brings_the_window_back
  _and_the_menu_is_on_the_right` says the menu is not on the left click
  and that a left click is `Show`; `a_call_opens_the_call_bar_while_the
  _window_is_minimized` drives the app the way eframe drives a window
  that is out of the way and says the bar opens.

One thing about the measurement is worth saying out loud: the icon in the
overflow popup has **no usable rectangle** for an automated click — the
shell reports its position as infinity — so the click was delivered the
way the shell delivers it, as the callback message to the tray's own
window. What the shell does with a click is not what changed; what the
app does with it is.

### The dependency cost: nothing

No new package: the menu moved with a flag the crate already has, and
the minimized state is egui's own. The dependency tree is **324
packages**, the same as M6.32.

---

## M6.34 — The text messages

*"It's would be nice to have text messages in softphone with SIP SIMPLE."*
*"Could you print status if message was failed in some reason?"*

A message is a line of text with a number on it. It is not a call: there
is no media, no dialog and nothing to hang up — the request is answered
and forgotten.

This is the **MESSAGE** method of RFC 3428, and this milestone is the half
that needs no subscription: the messages themselves, in and out, and the
page that shows them. The SIP SIMPLE half — the `message-summary`
subscription and the `Messages-Waiting` header of RFC 3840 — is **M6.35**.

### What happens

The **Messages** page is a page of its own, beside Call and History:

* on the left, the **conversations** — one per number, the newest first,
  the last message said under the number, and the number of messages
  nobody has read beside it;
* on the right, the **conversation that is open** — the messages, oldest
  first, and the composer at the bottom;
* in the tab, the **unread count**: `Messages (2)`.

**Enter** sends, and so does the **Send** button. The composer is emptied
**when the answer says the message went out** — and not one moment
before.

A message that comes in is stored before it is shown, so it is still there
after the app is closed. The conversation is keyed by the **number**, not
by the URI: `sip:6666@host` and `sip:6666@10.0.0.1` are one conversation,
because the number is what the user recognises.

### The request is built by hand

rsipstack 0.7.9 has no out-of-dialog request of its own, so the `MESSAGE`
is built the way M6.7 built the Busy Lamp Field's `SUBSCRIBE` — on the
template in `blf.rs`. The stack supplies the `Via`, the `Call-ID`, the
`From` with its tag, the `To`, the `CSeq` and the `User-Agent`; two
headers are added here, and they are the two that make it a message:

```text
Content-Type: text/plain; charset=utf-8
Content-Length: 11
```

The charset is named on purpose (RFC 3428 §3.1): a peer reading the body
knows the text is UTF-8 and does not have to guess at a code page.

A server that wants credentials answers `401 Unauthorized` first (RFC
3261 §8.1.3.2), and the request goes out again — the **same dialog**, with
the same Call-ID and the same `From` tag, a new CSeq and a new branch. The
digest is computed for the `MESSAGE` method, not for the method of the
request that came before it.

### The answer comes first

The `200 OK` goes out **before** the text is read. A `MESSAGE` that is not
answered is a message the peer sends again — and then the user sees it
twice.

The `MESSAGE` is routed **before** the in-dialog branch. RFC 3428 lets a
peer send a message inside a call's dialog as well as outside one, and an
in-dialog message carries a `To` tag: without this branch it would go to
the call layer, which has no dialog for it and would drop it without an
answer.

### A message that did not go out is not a message

A message that failed is **not stored** and it **does not appear in the
conversation** as if it had gone. What the user gets is the **status
line**, which says what happened:

```text
The message to 105 did not go out: the server answered 404
```

and the **composer keeps the text**, so it can be sent again. The
composer is emptied only when the answer says the message went out
(`The message to 105 is on its way.`).

That is the second thing the user asked for — *"print status if message
was failed in some reason"* — and it is a status line, not a dialog: the
app's status line is where it says things (M4.7), and a message that
failed is not worth a window that has to be dismissed.

### The messages are stored, and the count is computed

The `messages` table lives beside the `calls` and the `contacts` tables,
with an index on the peer and one on the time. The conversations are one
query, and it is the query that has to be right:

```sql
SELECT peer, peer_name, body, sent_at, unread FROM (
     SELECT id, peer, peer_name, body, sent_at,
            ROW_NUMBER() OVER (PARTITION BY peer
                               ORDER BY sent_at DESC, id DESC) AS rank,
            SUM(CASE WHEN direction = 'incoming' AND read = 0
                     THEN 1 ELSE 0 END)
                OVER (PARTITION BY peer) AS unread
     FROM messages
 )
 WHERE rank = 1
 ORDER BY sent_at DESC, id DESC
```

`ROW_NUMBER()` picks the newest message of each peer — one row per
conversation — and the window `SUM` counts what has not been read beside
it. The newest row wins a tie, so a message that was stored late still
shows up on top.

The database is **never touched on the interface thread** (§3, §6): the
UI sends a command over a channel, a task on the runtime does the work on
the blocking pool, and the whole state comes back over another channel —
the conversations, the messages of the open conversation and the unread
count, so the interface has one state to keep and not three that can
disagree.

### What is proved, and how

* **A `MESSAGE` that arrives is answered, and the text is published.**
  Over a real UDP socket (`crates/qsoftphone-sip/tests/messages.rs`): the
  peer sends a `MESSAGE`, the app answers `200 OK` with a `To` tag, and
  the bus carries the peer (`6666`), the name (`Alice`) and the text
  (`hello there`).
* **A `MESSAGE` that goes out carries the text and the length.** The same
  test reads the request off the wire: `Content-Type: text/plain;
  charset=utf-8` and a `Content-Length` that matches the body.
* **A refused message is a failure, not a message.** The peer answers
  `403 Forbidden`; the bus carries `Failed`, and nothing is stored.
* **A challenge is answered.** The peer answers `401 Unauthorized` with a
  `WWW-Authenticate: Digest`; the retry goes out on the same Call-ID with
  the CSeq bumped to 2 and `username="104"` in the digest.
* **Against the user's own Asterisk 22.8.0** at `193.178.169.164:5161`:
  the app sent `MESSAGE sip:105@193.178.169.164:5161` with
  `Content-Type: text/plain; charset=utf-8`; the PBX answered
  `401 Unauthorized` with `realm="asterisk"`; the request went out again
  with the digest on the same Call-ID and CSeq 2; the PBX answered
  `200 OK`, and the log says `the message was sent peer=105`.
* **And the failure, on the same PBX.** Before the user's dialplan had
  the `MESSAGE`, the same request was answered `404 Not Found`; the log
  says `the message could not be sent peer=105 error=the server answered
  404`, the status line said `The message to 105 did not go out: the
  server answered 404`, and the text stayed in the composer.
* **And the incoming direction, to the app's own socket.** A `MESSAGE`
  from `sip:6666@10.251.4.193` with the body `hello there` was answered
  `SIP/2.0 200 OK` (with a `To` tag), the log says `a message came in
  peer=6666`, and the page showed the conversation **Alice (6666)**, the
  message under it, and **Messages (1)** on the tab.
* **The six app-level tests.** The page draws; the open conversation shows
  its messages; the unread count is on the tab; a message that came in is
  stored and counted; a message that did not go out says so and keeps the
  text; a message that went out empties the composer.

### What is *not* in M6.34

* **The SIP SIMPLE subscription.** The `message-summary` subscription and
  the `Messages-Waiting` header are **M6.35**: the server's own count of
  the messages that are waiting, and the light that says there is one.
* **A conversation list from the server.** The list on the left is the
  **local** history — what this softphone sent and what it received.
  Asterisk's `res_pjsip_messaging` keeps no chat history to hand out.
* **Group messages.** A message to several peers is several requests, and
  this build sends one at a time.
* **Delivery reports.** There is no `message/cpid` and no delivery
  notification: a message that went out is a message that went out, and
  the answer that said so is the report.
* **The `Content-Type` of an incoming message is not checked.** The body
  is shown as text whatever it says it is — which is the right thing for
  a softphone that wants to show the message, and is not the same as
  understanding it.

### The dependency cost: nothing

No new package: the request is built on rsipstack's own `make_request`,
the storage is the `rusqlite` that was already there, and the page is
egui. The Windows tree is still **324** package names, measured the same
way.

---

## M6.35 — The message summary

*"It's would be nice to have text messages in softphone with SIP SIMPLE."*

M6.34 made the messages themselves. This is the other half of the
sentence — **SIP SIMPLE**: the part that says *there is something
waiting* without the user having to look at the Messages page.

There are two ways to be told, and a server may use either:

| | what it is | what it says |
|---|---|---|
| **the subscription** | RFC 3428 §4 — `SUBSCRIBE` to the `message-summary` event package, and a `NOTIFY` with a `simple-message-summary` document | how many |
| **the header** | RFC 3840 — `Messages-Waiting: yes` on the `200 OK` to the `REGISTER` | that something is waiting |

The subscription is the one that counts; the header is the one that
needs nothing at all. **Both** are read, and both say the same thing to
the interface.

### What happens

The subscription is made **after the registration succeeds**, because a
server that does not know the account cannot serve a summary for it:

```text
SUBSCRIBE sip:104@193.178.169.164:5161 SIP/2.0
Event: message-summary
Accept: application/simple-message-summary+xml, application/simple-message-summary
Expires: 3600
Contact: sip:104@181.28.198.57:5060
```

It is built by hand, on the same template as the Busy Lamp Field's
subscription ([`crates/qsoftphone-sip/src/summary.rs`]): rsipstack 0.7.9
has no out-of-dialog SUBSCRIBE of its own. The digest is answered the
same way — the same Call-ID, a new CSeq, a new branch — and the
subscription is **refreshed** before it expires, because a subscription
that is not refreshed ends, and a count that stopped being refreshed is a
count that stopped being true.

The `NOTIFY` is answered `200 OK` **before** the document is read, and
the document is the one of RFC 3428 §4.3:

```xml
<simple-message-summary xmlns="urn:ietf:params:xml:ns:simple-message-summary">
  <count>3</count>
  <urgent-count>1</urgent-count>
  <deleted-count>0</deleted-count>
  <message waiting="true">sip:alice@example.com</message>
</simple-message-summary>
```

The **panel** says it where the user is looking — above the lamps,
because the lamps are about other people and this is about us:

```text
MESSAGES
●  1  104   3 waiting
```

and the **Messages page** says the whole of it: *The server says 3
messages are waiting.*

### The two counts are not the same count

The header says **that** something is waiting; the subscription says
**how many**. So the two are not allowed to fight:

* a header that says **no** takes the indicator away, whatever the count
  was — the server has said there is nothing waiting;
* a header that says **yes** does **not** erase the count the
  subscription gave — the header carries no count, and a count of zero
  from it means *no count*, not *no messages*.

### The document is read by hand

The XML document is read by hand, in the core
([`qsoftphone_core::sip::summary`]) — a namespace is not a name, and the
tags that matter are the ones the RFC names. The other shape is read
too: RFC 3842's header form (`Messages-Waiting:` and `Voice-Message:` in
the body), which the stack parses.

One trap is worth naming: **`<urgent-count>` is not `<count>`**. A
reader that looks for "count" and takes what follows reads the urgent
count and calls it the count. The tag is read to its end, so the two
cannot be confused.

### The Accept names two types

This is the one place where the RFC and the server disagree, and the
disagreement was worth reading the server's source for.

RFC 3428 §4.3 names the document `application/simple-message-summary+xml`.
Asterisk registers its body generator under
`application/simple-message-summary` — **without** the `+xml` — and it
looks the type up with an exact comparison:

```c
/* res_pjsip_pubsub.c */
if (!strcmp(gen->type, type) && !strcmp(gen->subtype, subtype)) {
```

So a subscription that asks only for the RFC's type finds no generator,
and Asterisk answers `489 Bad Event`. The `Accept` header therefore
names **both**, in one header, which is legal and which Asterisk takes
one value at a time:

```text
Accept: application/simple-message-summary+xml, application/simple-message-summary
```

The RFC's type is offered first, and Asterisk's own type is the one
that is used. The change is visible from the outside: the same
subscription against the same server answered `489 Bad Event` before and
answers `404 Not Found` now — which is a different code, in a different
place, and the right one to be in.

### What is proved, and how

* **The subscription asks for the right thing.** Over a real UDP socket
  (`crates/qsoftphone-sip/tests/summary.rs`): the peer sees
  `SUBSCRIBE sip:104@…` with `Event: message-summary`, both types in the
  `Accept`, `Expires: 3600` and a `Contact` the server can answer to.
* **The summary is read from the notification.** The peer answers the
  subscription `202 Accepted`, sends a `NOTIFY` with the document of
  RFC 3428 §4.3, and the app answers it `200 OK` and publishes the
  count: `3`, and `1` urgent.
* **A summary of somebody else is not published.** A `NOTIFY` on a
  dialog of its own is not our count, and it does not become one.
* **The header is read.** `Messages-Waiting: yes;voice=2` on a
  `REGISTER` answer says that something is waiting; a `REGISTER` answer
  without the header says nothing at all.
* **The four app tests.** The panel says how many are waiting; the
  Messages page says the same in a sentence; a server that says *no*
  takes the indicator away; and a header without a count does not erase
  the count.
* **Against the user's own Asterisk 22.8.0** at `193.178.169.164:5161`:
  the app sent the `SUBSCRIBE`, the PBX answered `401 Unauthorized` with
  `realm="asterisk"`, the retry went out on the same Call-ID with the
  digest and CSeq 2 — and the PBX answered **`404 Not Found`**.

### What the 404 means

It is the PBX's answer, and it is Asterisk's own code for it. In
`res_pjsip_mwi.c`:

```c
aor = find_aor_for_resource(endpoint, resource);
if (!aor) {
    ast_debug(1, "Unable to locate aor %s. MWI subscription failed.\n", resource);
    return 404;
}

if (ast_strlen_zero(aor->mailboxes)) {
    ast_debug(1, "AOR %s has no configured mailboxes. MWI subscription failed.\n", resource);
    return 404;
}
```

The MWI of Asterisk is **voicemail**: the count is the count of a
**mailbox**, and an AoR with no `mailboxes` in `pjsip.conf` has nothing
to report and cannot be asked. The same is true of the `Messages-Waiting`
header — the registrar sends it when the account has a mailbox, and the
user's registrar sends no such header at all.

So the app's side is complete and the server's side is the user's: a
`mailboxes` on the AoR, and the two modules that serve the package
(`res_pjsip_mwi` and `res_pjsip_mwi_body_generator`).

### The dependency cost: nothing

No new package: the subscription is built on rsipstack's own
`make_request`, the document is read by hand, and the panel is egui.
The Windows tree is still **324** package names, and the lock file is
still **600** entries.

---

## M7 — The forward, and the video

*M7.1 and M7.2 are built. The video is here: the session, the codec, the
camera, and the rule that a server which refuses the picture does not cost
the call. It was asked for after M6.35.*

Two features, and they did not belong in one milestone. The **forward**
is signalling and history, and it fits this tree exactly — and it is
done. The **video** brings a C library into a build that has none, and
§8 of the brief puts it out of scope; it is scheduled anyway, and the
cost is written down here rather than found out in the middle of the
milestone.

### M7.1 — The forwarding rule

*"Nope. 501 on video offer. let's skip h265 for a while. Codecs should be
configurable in man settings also as video source. I mean unconditional
forward or with selected delay. All calls with 0 delay. Settings per
accout."*

**What was asked for:** an **unconditional forward**, or a forward after
a **selected delay**, on **every call** of the account, with the delay
**0** by default — and the setting is **per account**. So the softphone
gets a *rule*, not a button: an account can say *everything that comes
in goes to 200*, and it goes at once.

**What the C++ has.** No forward at all. `src/ui/Dialer.qml` has a
`transferPopup` — the blind and the attended transfer of a call that is
**up** — and `CallController.cpp` picks account 1 for the transfer's
realm "because the user is forwarding an existing call and the
transfer should land in the same realm as the call they're already on".
Nothing there forwards a call that is still **ringing**, and nothing
there writes the forward down.

**What this build already had.** The `302 Moved Temporarily` of M6.1: a
button on the incoming-call screen that sends the caller somewhere else,
with a `Contact` naming the target. The call is never answered and the
**server** does the moving. What was missing is that nothing *triggers*
it by itself, and that nothing **records** it.

#### The setting — on the account editor

The rule is the account's own, and it is a block of its own — a rule the
user cannot find is a rule that is never set:

| field | meaning |
|---|---|
| `forward_to` | the number the calls go to (empty = no forwarding) |
| `forward_delay_sec` | how long the call rings before it is forwarded — **0** = at once |

A delay of **0** is the unconditional case: the call is forwarded the
moment it arrives and the user never hears it. A delay of **N** is the
*no answer → forward* case: the call rings for the user for N seconds,
the `180 Ringing` goes out as usual, and if nobody answers it the `302`
follows when the time is up. The default is **0** — every call, at
once.

The fields are on the **account page**, under a **FORWARDING** header,
just above **Save**:

```text
FORWARDING
Every call that comes in on this account is sent to the number below — at
once, or after it has rung for a while.
Forward to: [  200  ] after [ 0 ] seconds
Zero seconds forwards the call the moment it arrives. Leave the number
empty to turn the forwarding off. The call is recorded in the history as
Forwarded.
```

**Save** writes the rule to the account **and** into the live session
(`push_forward_rule`), so a rule the user changes takes effect at once
— a rule that needed a re-registration to take effect would be a rule
nobody would use.

#### What happens

The rule lives in the SIP layer, on the account's own session
(`AccountSession::forward`), and it is armed in
`handle_incoming_invite` right where the auto answer is armed — the
same way, on the runtime and not on the interface thread (§3):

```text
INVITE comes in
  → 100 Trying, 180 Ringing
  → the rule is read
  → delay 0: the 302 goes out now
    delay N: the 302 goes out in N seconds
  → the 302 carries the target in its Contact
  → the call is never answered here
```

The forward is the **existing** `302 Moved Temporarily` (RFC 3261 §21.4):
the caller is told to try the target instead, and the **server** does
the moving. The target is a number or a SIP URI, and a bare number is
made into a URI the way a dialled number is — `sip:200@` the account's
own registrar — so the call lands in the realm it came in on.

The forward goes out **only while the call is still ringing**: the user
may have answered it, or declined it, in the meantime, and a call that
was answered is not one to forward. That check is the same one the auto
answer makes (`may_act_while_ringing`).

A rule that forwards **at once** keeps the call off the screen: the
call's state becomes **forwarded**, so there is no incoming-call modal
and no call bar — a modal for a call that is gone is a modal the user
cannot dismiss. The call is still a call, and it is still in the
history.

#### The call ends when the `302` goes out

A forwarded call is over the moment the `302 Moved Temporarily` goes
out: the app is not in it any more — it moved it on. The peer will not
say so, because a moved call is not a call that was hung up, and the
dialog stays in `Early` until something else finishes it. Without this
the call would ring for ever on the screen, and it would **never reach
the history** — which is the whole point of the feature.

So the call layer says so itself: the `302` ends the call, with the
`302` as the code, and the end goes through the same channel the
dialog's own states go through — so the call's end is published in the
one place that publishes a call's end, and the dialog is cleaned up
with it. A call is recorded **once**: the row is the call's, not the
end's, and a dialog that ends later must not write a second row.

#### The record — the point of the feature

`history_direction` turns every unanswered incoming call into **missed**
unless the code is `603`, and a `302` is not a `603` — so a call that
was forwarded away would land in the history as a call that was let
ring, and the number it was sent to would be thrown away. The `forwarded`
flag is therefore passed **explicitly** to `classify_result` and
`history_direction` rather than inferred from the `302`. The row of a
forwarded call:

| field | value | why |
|---|---|---|
| `direction` | `incoming` | the caller is still the caller (§5.3) |
| `remote_number` | the caller's number | §5.3 — never our own extension |
| `dialed_number` | the resolved dialled number | §5.1 |
| `forwarded_to` | **the target** | **a new column** — where the call went |
| `sip_code` | `302` | the server's own answer |
| `answered` | `false` | nobody here answered |
| the result | **Forwarded** | **not** *Missed* |

The result is a badge of its own (amber), the legend gets a row, and
the **missed-call count does not move**: a forwarded call is not a
missed one, and the number that counts them has to be right.

The column is **new**, so the database is migrated: `calls.forwarded_to`
is added to the existing rows as `NULL` and read leniently, and the
two account columns are added with their defaults — `forward_to` empty
and `forward_delay_sec` **0**, so an account that was there before is
an account with no rule.

**The one-off forward stays.** The button on the incoming-call screen
says **Forward** and forwards that one call now, with the same column
and the same badge — the button was called *Redirect* before, and it is
called *Forward* now because the call page already has a **Transfer**
button that does something else, and because *forward* is the word the
user asked for. The rule is what is new.

#### What is proved, and how

* **The `302` goes out over a real UDP socket** —
  `crates/qsoftphone-sip/tests/forwarding.rs` sends an INVITE the way a
  PBX sends one and reads what comes back: the `180 Ringing`, the
  `302 Moved Temporarily`, and the `Contact: sip:200@example.com` in
  it. The call is **never** answered — no `200 OK` goes out. And the
  call **ends**: the end comes through the same channel the dialog's
  own states come through, with the `302` as the code.
* **A rule with a delay waits.** The same test with a delay of one
  second: half a second in, the call is still the user's and there is
  no `302`; after the delay, the `302` is there.
* **An account with no rule keeps the call ringing** — no `302`.
* **The rule is saved with the account** and comes back into the form
  when the account is opened again — the app's own test, on the real
  store.
* **A call the account forwards at once is not asked for** — no modal,
  and the call's state is **forwarded** with the target on it.
* **The history row says it**: the badge reads **Forwarded**, and the
  details say **Forwarded to: 200**.
* **The call is recorded once.** The row is the call's, not the end's:
  a forwarded call ends twice — the `302` ends it here, and the dialog
  may end later as well — and the second end must not write a second
  row. The app's own test writes the row and reads the database back.
* **The column round-trips** and the old rows survive the migration —
  the core crate's own tests.

#### The dependency cost: nothing

No new package: the `302` is the one M6.1 already had, the rule is a
struct of its own, and the timer is tokio's. The Windows tree is still
**324** package names, and the lock file is still **600** entries.

### M7.2 — The video session, with H264 and the camera

**The brief puts video out of scope.** §8: "Video calling". The user asked
for it, so it is here — but the cost is real, and it is written down here
rather than found out in the middle of the milestone.

**A server with no video in it answers `501 Not Implemented`.** That is the
rule the softphone has to live by — and it is **not** what the user's own
server does. The offer with the picture in it was measured against that
server (Asterisk 22.8.0 at `193.178.169.164:5161`), and it was answered
**100 Trying → 180 Ringing**, and on a later call **200 OK** with a video
address of its own (`remote=Some("193.178.169.164:50428")`). No `501` was
ever received from it: **that server carries the video.**

The rule is still the right rule, and it decides two things:

* **A `501` to an offer that carries video must not lose the call.** A user
  who turned the camera on dialled a person, not a video codec. So the `501`
  is not the end of the call: the video goes, and the call is placed again
  without it. The refused attempt still ends the way any refused call ends
  — the history says `501` — and the call that follows is a call of its own.
* **The video is proved without the server.** The loopback peer — the
  hand-written one that proves the calls in
  `crates/qsoftphone-sip/tests/loopback_call.rs` — refuses a video offer
  with `501`, and the call is placed again without the picture and
  answered. A feature proved only against a loopback is labelled as such,
  here and in the milestone's own notes.

**What the tree already has.** `rtc-rtp 0.21.1` ships both halves of
the RTP layer for **VP8, VP9, H264 and H265**: a `Payloader` for each
(`Vp8Payloader`, `Vp9Payloader`, `H264Payloader`, `HevcPayloader`) and
a `Depacketizer` for each (`Vp8Packet`, `Vp9Packet`, `H264Packet`,
`H265SingleNALUnitPacket`). The packets are already there; nothing in
the tree can **make** a frame.

**What was missing.** An encoder and a decoder. There is no pure-Rust
VP8, VP9 or H264 encoder, and none that is both maintained and
dependency-light. And a camera: nothing in the tree could open one.

**The milestone was cut as one, not two.** The plan had an M7.2 that was
plumbing with no codec behind it and an M7.3 that put the codec in. A
codec picker with no codec in it is a lie on the screen, so the two were
folded: **H264 is in this milestone**, and the picture that the settings
promise is a picture that comes.

#### The SDP: a second media line

The offer gains an `m=video` line beside the `m=audio` one, with its own
port, its own payload type and its own parameters:

```text
m=video 51234 RTP/AVP 96
a=rtpmap:96 H264/90000
a=fmtp:96 packetization-mode=1;profile-level-id=42e01f
```

The clock is **90 kHz** (RFC 6184 §8.1), so a frame at 15 fps is 6000
units long. `packetization-mode=1` is the single-NAL-unit mode, and
`profile-level-id=42e01f` is the **baseline profile at level 3.1** — what
a desk phone and a softphone both understand.

**The answer carries our own port**, and the peer's payload type is
echoed back: RFC 3264 §6 says the answer may only name media the offer
listed, and the payload type is the peer's choice to make. The answer
also uses **our** `fmtp` — the parameters describe what we do with the
stream, not what the peer asked for.

**An answer with no video in it is byte-identical to the audio-only
answer.** The offer and the answer are written by hand in
`qsoftphone-sip/src/sdp.rs`, and a line that is not there must leave no
trace: a peer that never asked for a picture must not find one in the
answer.

**A peer that answered `m=video 0` has said no.** That is the polite way
of saying it (RFC 3264 §6), and it is read as no: the video is dropped and
the audio goes on. A call is not lost because the picture was refused.

#### Two RTP streams on one call

The media plane is built around one audio session — one socket, one
sender, one jitter buffer — so the video is a **second socket**, a second
port and a second sender, and the SDP names both ports. The video session
is a **handle** (`Arc` inside), not an owner: the interface reads the
status of a call and the frame that is on the screen while the call
itself is still being set up on another thread, and §6 of the brief
forbids the interface waiting for anything.

The frames are **polled, not pushed**: the session keeps the newest frame
and hands it over once. A frame that is late is dropped rather than
shown — a picture that is a third of a second late is not the call any
more.

**The marker bit means the opposite thing in video.** In audio it is on
the **first** packet of a talkspurt; in video it is on the **last**
packet of the access unit (RFC 6184 §5.1). The receiver gathers the NAL
units until the marker arrives, and only then decodes. Getting this
backwards is a picture that never arrives, or one that arrives half
decoded.

#### H264, through `openh264`

**The codec:** `openh264` 0.9.10 — the Rust wrapper (BSD-2) over
Cisco's `openh264-sys2`, whose `source` feature compiles Cisco's own C
source **inside the tree** (`openh264-sys2/upstream/`): no system
package, no network at build time.

**What it costs in the tree:** **three packages** — `openh264`,
`openh264-sys2` and `nasm-rs` (the assembler for the x86 parts).
`cc`, `walkdir`, `sha2` and `wide` are already in the tree. The lock
file goes from **600** entries to **603**; the Windows tree, counted with
`cargo tree --edges normal`, goes from **324** package names to **326**
(`nasm-rs` is a *build* dependency of `openh264-sys2`, so it is in the
lock file and not in the normal-edge tree). The build grows by the size of
Cisco's C source, and the first build takes a minute or two longer than
the others.

**The licence:** the wrapper is BSD-2, and Cisco's own terms cover the
H.264 **patent** — free for open-source and personal use, and a
royalty on a binary handed to third parties. For a personal softphone
that is not a problem; for a product it is.

**Why H264 first:** it is the codec the desk phones and the servers
already know, and `openh264` is the only one of the four with a clean
Rust wrapper, a vendored source and the same MSRV as this tree (1.85).

#### The keyframe, and the parameter sets

**A keyframe every two seconds.** The codec codes the first frame of a
stream as a keyframe and every frame after it as a difference. A peer that
joined the call late — or that lost the first packet — therefore has
nothing to decode from and never will: a difference depends on the frames
that came before it. So the sender asks the codec for a keyframe every two
seconds, and the keyframe carries the **sequence parameter set** and the
**picture parameter set** with it. Two seconds is long enough that the
keyframes do not cost the bit rate and short enough that a peer is back in
the picture before the user has noticed it was gone.

**The parameter sets travel in the stream.** RFC 6184 §8.2.2 lets a peer
put the parameter sets in the SDP instead of in the stream; this build
sends them **in-band**, with every keyframe, which is what RFC 6184 §5.2
calls mode 1. The offer is built before the camera is open, so our own
parameter sets are not known when the `fmtp` line is written — and a peer
that insists on having them in the SDP is a peer this build does not
satisfy yet. That is written down here rather than found out on a call.

**And the parameter sets of the peer are read.** A peer that puts its
parameter sets in the SDP has not sent them in the stream, and the decoder
cannot read a picture without them: the `sprop-parameter-sets` of the offer
or the answer are read out of the `fmtp` line, turned back into the NAL
units they are, and handed to the decoder in front of the first picture.
The base64 is decoded in the media crate, next to the codec that needs it
— **no new package for it**.

#### The camera: DirectShow, not Media Foundation

The camera is opened through **DirectShow**, with the `windows` crate that
is **already** in the tree — features only, **no new package at all**.

**Media Foundation was tried first and does not work on this machine.**
`MFEnumDeviceSources` returns `MF_E_NOT_FOUND` with an empty attribute
store, and `mfdsm.dll` — the bridge that lets Media Foundation see
DirectShow devices — is missing from `System32`. The camera is there and
is well: `Get-PnpDevice -Class Camera` says *HP TrueVision HD Camera*,
and DirectShow sees **both** cameras. So the device list and the capture
go through DirectShow, where the same machine hands over a real frame —
proved outside this build first, with `ffmpeg -f dshow`, which took a
640×360 picture off the camera.

The camera hands the frames over in **YUY2**, which is turned into the
I420 the codec wants. The capture runs on a thread of its own — the
system's capture call blocks until a frame is ready, and the interface
thread must never block on anything (§3, §6) — and the device is let go
of when the call ends, because a camera that is held open keeps the other
programs out of it.

#### The main settings

Everything about the video is **global**, the way the sound settings are:
the camera is a device of the machine, not of an account. The settings
page grows a **VIDEO** section beside the sound one:

* **Send the picture** — the switch. Off is the ordinary case: a call is
  a voice call until somebody turns the camera on, and a peer that has no
  video never has to say no. It has to be known **when the call is
  placed**, because the offer carries the `m=video` line.
* **Camera** — the picture's source, read on the runtime like the sound
  card's devices.
* **The video codecs**, in the order the offer names them, with the same
  ▲ ▼ × controls the audio codecs have.

The settings reach the call layer **now**, not at the next start: the
call layer keeps a copy of the settings, and a copy that is not the one
the user has just changed is a copy that offers the old picture.

#### The call page

The **video panel** sits under the media line: the remote picture as an
egui texture, with a one-line status under it — the codec, whether the
video is running, and what went wrong if something did. The picture keeps
its own shape: a wide camera and a tall one are both cameras. The texture
is **kept** between the frames — a new one every frame would make the
graphics card upload a picture that has not changed.

#### The 501 rule, in full

* **Outbound.** The offer carries the picture. A server that has no video
  in it answers `501`. The dialog ends, the video goes, and the call is
  **placed again without it** — the same target, the same account, the
  audio as it was. The refused attempt still publishes the end of a call,
  the way any refused call does.
* **Inbound.** The peer offered a picture and we answer with one, naming
  our own port and the peer's payload type. The peer offered no picture
  and the answer has none — RFC 3264 §6 does not allow an answer to
  introduce media the offer did not list.
* **Neither half can lose the call.** The audio goes on in every case.

#### The live proof: the real app, the real camera

The picture was measured, not assumed. The real app, with the camera on,
called a peer on this machine over a real socket, and the peer counted what
arrived:

* **The offer carried the picture.** `m=video 52638 RTP/AVP 96`, with the
  port the app's own video socket was bound to, and
  `a=fmtp:96 packetization-mode=1;profile-level-id=42e01f`.
* **314 RTP packets arrived in a 14-second call** — payload type 96, one
  SSRC, the 90 kHz clock advancing (1072903504 → 1073731504), payload sizes
  from 9 to 1188 bytes and 297 163 bytes in all.
* **The stream on the wire was decodable**: **5 sequence parameter sets, 5
  picture parameter sets, 35 fragments of an IDR slice and 274 ordinary
  slices** — the parameter sets and the keyframes are there, every two
  seconds, as the rule says.
* **The marker was on 139 of the 314 packets** — one per frame, on the
  **last** packet of the access unit, which is RFC 6184 §5.1 and the
  opposite of what the audio does.
* **And the picture came back.** The peer echoed the stream, and the app
  **decoded every frame it had sent** — 138 sent, 138 decoded, none lost
  (`sent=138 received=138 lost=0`): the camera, the encoder, the RTP, the
  depacketizer and the decoder, all of them, over a real socket.

Against the **user's own server** the offer with the picture was accepted:
`100 Trying` → `180 Ringing`, and on a later call `200 OK` with a video
address of its own. That server carries the video.

#### What is proved, and how

* The **picture goes over a real UDP socket**: two video sessions on the
  loopback, a frame pushed into one, decoded out of the other, at the
  right size — and the picture that comes back is the picture that was
  sent (H.264 is lossy, so the bytes are not the same, but the two halves
  of the test pattern are still two halves).
* The **offer and the answer** carry the `m=video` line, the answer names
  the port that is bound, and an offer with no video gets an answer with
  no video — byte for byte the audio-only answer.
* The **501 rule**: the loopback peer refuses a video offer with `501`,
  and the call is placed again without the picture and answered.
* The **keyframe**: the codec is asked for one every two seconds, and the
  access unit that comes out of it carries the sequence parameter set and
  the picture parameter set with it — so a peer that joined late is back
  in the picture.
* The **parameter sets of the peer**: a peer that puts them in its SDP
  and sends the picture without them is decoded — over the loopback and
  over the SIP layer, where the offer is read, the sets are handed to the
  decoder and the picture comes back.
* The **settings** carry the switch, the camera and the codec list, and
  they reach the call layer and the settings file.
* The **picture reaches the screen**: the frame becomes a texture, and
  the same frame keeps the same texture.
* The **camera** gives real frames from the real camera on this machine.

#### What is not in this milestone

* **The local picture** — the small picture-in-picture of the user's own
  camera. The panel shows the **remote** picture; the local one is the
  camera's own preview, and it is another thing.
* **Our own `sprop-parameter-sets` in the offer.** The parameter sets
  travel in the stream, in-band, with every keyframe — not in the SDP.
  The offer is built before the camera is open, so they are not known
  when the `fmtp` line is written, and a peer that insists on having
  them in the SDP is a peer this build does not satisfy yet.
* **The screen share**, and the recording of a video call.
* **VP8 and VP9**, which are M7.4.
* **H265**, for the two reasons above.

### M7.3 — folded into M7.2

The plan had M7.2 as the plumbing and M7.3 as the codec. They were cut as
one milestone: a codec picker with no codec behind it is a lie on the
screen, and the picture the settings promise has to be a picture that
comes. **H264** is therefore in [M7.2](#m72--the-video-session-with-h264-and-the-camera),
and there is no separate M7.3 to build.

### M7.4 — The second video codec: VP8 and VP9

**The problem:** there is no clean Rust binding for libvpx.
`env-libvpx-sys` 5.1.3 (MPL-2.0) links the **system** libvpx, which
breaks §6 ("no system packages"), and `vpx` 0.3.1 is from 2015 and
does not build on a modern Rust.

**The way in:** a **bundled FFmpeg** — `ffmpeg-next` with
`ffmpeg-sys-next`'s `build` feature compiles FFmpeg from source
(LGPL-2.1 by default). FFmpeg's native **VP8 and VP9 decoders** are in
by default, so *receiving* VP8 and VP9 needs nothing else; the
**encoders** come from libvpx (`build-lib-vpx`), which is BSD-3 and
keeps FFmpeg on its LGPL feet.

**What it costs:** two more Rust packages and a very large C build —
FFmpeg is minutes of compile time and megabytes of object code. The
package count does not show that; the build time does. The LGPL
obligations come with it: the licence notice and the source of the
library.

**The order inside the milestone:** receive VP8 and VP9 first (the
decoders are free), and only then the encoders.

### H265 — deferred, not dropped

**x265 is GPL-2.0-or-later** (a commercial licence is on offer from
MulticoreWare). Linking it would make this whole application GPL, and
this application is not GPL. Decoding only would be `libde265`
(LGPL-2.1), but there is nothing to decode.

**And there is no H265 on the other end.** Asterisk's video formats are
JPEG, H.261, H.263, H.263+, **H.264**, **VP8** and **VP9** — there is
no H265 in it at all, and RFC 7798's payload would have no peer.

So H265 is **deferred**, not refused: it is on the
[backlog](#backlog--low-priority) with the two reasons it is not here,
and it comes back when there is a reason to pay for them — a GPL
decision, and a peer that speaks it.

### The dependency cost: nothing, three packages, and a whole library

The Windows tree was **324** package names before M7 and the lock file was
**600** entries. M7.1 costs **nothing** — the `302` is built, the
history column is a column, and the account has a place to keep two
more fields.

M7.2 costs **three lock entries** — `openh264`, `openh264-sys2` and
`nasm-rs` — and **two** names in the normal-edge tree, because
`nasm-rs` is a *build* dependency of `openh264-sys2`. The lock file goes
from **600** entries to **603**, and the tree from **324** names to
**326**.

The camera costs **nothing at all**: the `windows` crate is **already**
in the tree, and DirectShow is a **feature** of it, not a package. That
is the whole reason the camera is DirectShow and not `nokhwa` — which
would have brought its own core and its own per-platform bindings.

M7.4 costs **two** more packages and the whole of FFmpeg.

### What is *not* in M7

* **Forwarding on busy**, and forwarding a call that was answered. The
  rule is unconditional or delayed; the busy case needs the app to
  know the line is busy, and the other leg to be joined — a bridge,
  two RTP streams and a mixer.
* **The screen share**, and the recording of a video call.
* **H265**, for the two reasons above.
* **A picture in the call bar** — the bar says who is calling; a
  picture in it is another thing.

---

---

## Policy decisions

Taken from the brief, recorded here so they are not re-litigated:

* **A rejected transfer is reported, never swallowed.** If the server
  rejects the REFER, the error is shown and the call is *not* left
  running as if the transfer had succeeded.
* **A failed transfer keeps the original call up.** §5.6 offers two
  options — keep the original call so the user can retry, or release
  it. This crate **keeps it up**. Releasing on failure loses a call
  that was still good, and the user cannot retry a call that no
  longer exists. The original leg *is* released on success, because
  that is what "transferred" means (§5.6, and the bug the C++ had).
* **Session recording and the CRM webhook endpoint are opt-in per
  account.** Neither is enabled by default.
* **The REST API is bearer-token authenticated**, and the admin bind
  address defaults to localhost.

---

## Milestones

| | Scope | State |
|---|---|---|
| **M0** | Workspace, pinned dependencies, tracing, config load/save, account CRUD in SQLite, the SIP pure functions with their tests | **done** |
| **M1** | Registration: rsipstack transport, digest auth (MD5 + SHA-256), register/unregister, registration state surfaced to the UI | **done** |
| **M2** | Calling: outbound INVITE, inbound INVITE with automatic 180 Ringing (§5.4), answer, decline, hang up without a forced code (§5.5), DTMF | **done** |
| **M3** | History: SQLite persistence with the §5.3 semantics, redial using the resolved dialled number (§5.1), searchable list in the UI | **done** |
| M4 | Media: `rtc` RTP + `cpal` audio — SDP negotiation, send/receive audio, mute, codec selection | **done** |
| **M4.1** | Codecs & the sound card: G.722 (wideband), the codec list on a settings page, the device pickers, the test sound, the redial of an incoming call | **done** |
| **M4.2** | The jitter buffer: the playout waits for the buffer to fill, and a lost frame is concealed | **done** |
| **M4.3** | The sound card's channels: one value per frame, not per slot — the audio was being played at double speed | **done** |
| **M4.4** | The pitch wobble: the playout no longer trims its rate to chase the peer's clock — that *was* the dithering | **done** |
| **M4.5** | The stale call and the real-time callback: unregistering ends the call and closes the sound card, and the callback no longer takes a lock | **done** |
| **M4.6** | The history row, the legend, and the remote session: the redial is in the row, the rows have a key, and a call with no microphone still sends | **done** |
| **M4.7** | The history as a table, the dialpad, and the timestamps: the history has a header row, the timestamps carry the seconds, the status line goes back to "Ready.", and the dialpad is in the header of the call page | **done** |
| **M4.8** | The keypad in the middle, the window that wakes up, and the echo test: the dialpad is centred in the call page, the app asks egui to redraw ten times a second, and the microphone is played back through the speaker with the device names in the report | **done** |
| **M4.9** | The microphone tells the truth, and the calls are the ones that are up: the echo test has a level meter and says the level in decibels, a call says how many frames it sent, and the call page lists only the calls that are up | **done** |
| **M4.10** | The details are under the row they belong to: the history table is drawn by hand with fixed columns, an expanded row opens its details **under itself** instead of below the whole table, and the table fits the window | **done** |
| **M4.11** | Where the silence is: the call row carries a live peer meter, the three levels in decibels, and a sentence that names the place the silence is in; the media path is measured end to end against the real PBX | **done** |
| **M4.12** | The codec the peer chose, and the frames that never came: our own codec preference decides the session, the jitter buffer holds a peer's bursts, the frames that never arrived are counted and said out loud, and the clock runs at fifty frames a second even with no microphone | **done** |
| **M4.13** | The two captures, side by side: the user's own pcap, read packet by packet, against MicroSIP's call in the same file — the loss was the environment, the echo is faithful, and the one difference left was the marker bit, which is now set only where a talkspurt starts | **done** |
| **M4.14** | The echo test comes back: the sound card is busy while a call is **up**, not while one is selected — so the test works again after a call, and the test sound waits for the card instead of playing over a call | **done** |
| **M4.15** | The volume controls, and the preamp: the microphone gain is applied for the first time, it goes above unity, and both directions have a knob — live on the call page, and as the default in the settings | **done** |
| **M4.16** | The call is said once: the media logged what the call did when it stopped *and* again when the session was dropped, so every call was in the log twice | **done** |
| **M5** | Transfer: blind and attended REFER per §5.6, a `Replaces` that names the consultation by all three of its identifiers, the NOTIFY progress over RFC 3515 §3.4, the original leg released when the new leg is answered, and the PBX feature code | **done** |
| **M6.1** | The sounds and the redirect: a ringtone on an incoming call with a file and a volume in the settings, a generated ringback on a 180 without SDP, and a 302 Moved Temporarily from the incoming-call screen | **done** |
| **M6.2** | The ringtone per account, the call the panel shows, and the hold: a ringtone file on the account, the panel following the call that is up, and the attended transfer putting the original leg on hold | **done** |
| **M6.3** | The consultation that dies: the transfer popup following the consultation, a dead consultation offering no transfer, a failed transfer putting the original call back on the line, and the `Replaces` header the server reads | **done** |
| **M6.4** | The file the user picks: a native **Browse…** dialog for the ringtone, on the settings page and on the account editor, with the WAV filter, the **Reset** button, and a file that is checked before it is accepted | **done** |
| **M6.5** | The transfer completed while the target is ringing: **Complete transfer** is live as soon as the target rings, the server finishes the transfer, and a consultation that dies after the REFER is the server's business rather than the user calling it off | **done** |
| **M6.6** | The headers an account puts on its own calls: a per-account list of `X-var1=…` that goes on the INVITE, with `$callerid` / `$called` / `$user` / `$account` as the values | **done** |
| **M6.7** | The Busy Lamp Field: RFC 3903 `dialog` **and** `presence` subscriptions, the two kinds of `NOTIFY` document read by hand, and the lamps in the left panel below the accounts — each lamp a button that dials the number the account has for that extension, and each lamp able to say *busy*, *ringing*, *free*, *offline* or *unknown* | **done** |
| **M6.8** | The account page you can get through: the page scrolls, the custom headers and the watched extensions fold away, and the **+ Add** button opens the form for another account and scrolls to it | **done** |
| **M6.9** | Every account is a group: the selected account is open, the others are folded to their title with all their fields in them, each account has a form of its own, and every lamp in the panel says the account that watches it | **done** |
| **M6.10** | The account is made with everything it is: the form for another account carries the domain, the outbound proxy and the two header names, the accounts are numbered, and every lamp is numbered in its own account | **done** |
| **M6.11** | The lamp is one line: the lamp, the account's number, the extension, the lamp's number and the state — the `from acc … · unknown` line under it is gone | **done** |
| **M6.12** | Opus: the codec itself (`rusty-opus`, one package and no dependencies of its own), the offer that names it on 111 with `opus/48000/2` and the parameters of RFC 7587 §7, an RTP layer that carries packets of whatever size the codec chose, and a 48 kHz clock whose timestamp advances by 960 | **done** |
| **M6.13** | The account's status: a button per account that says **Ready**, **Online** or **Pause** and lets the user pick another one, and the account's **action** — dial a code (DTMF if a call is up, a call if there is not), run a script, run an HTTP query, or name a plugin that is not there yet | **done** |
| **M6.14** | The statuses are the user's: a **global** list in the main settings with a status of their own added inline, a **colour** and a **hook** on each of them, the hook on the **status** rather than on the account, the status picked in the **accounts list**, and an HTTP hook with a **method** and a **body** | **done** |
| **M6.15** | The history says which **account** the call was on: a column in the history table, and the account in the details of the row | **done** |
| **M6.16** | The capture starts when the agent is ready: the action, the **start script** and the **stop script** on every status, the trigger that says *every time it is set* or *only when it becomes active*, the stop script at the closing of the app, and the scripts in `scripts/` that start and stop a capture with a PID file | **done** |
| **M6.17** | The action and the capture run **together**: the status dials the server *and* the capture starts in the same breath, the start and the stop attach to any status, and the app exit kills the capture — the shape M6.16 guessed at, corrected | **done** |
| **M6.18** | The window is drawn when something happens: the graphics backend is the user's choice and the light one (OpenGL) is the default, so the driver's shader compiler is not loaded — **428 MB → 106 MB** — and the events wake the window instead of the app drawing itself ten times a second — **6.0 % → 1.1 %** of one core | **done** |
| **M6.19** | A dummy script for checking the scripts: `scripts/dummy-run.ps1` starts nothing and writes a line into `script-runs.log`, so the start script, the stop script, the trigger and the exit code can each be checked on their own | **done** |
| **M6.20** | The status the app starts from: a **Default status after restore** in the statuses settings, and every account is put back into it when the app closes — silently, so nothing starts on the way out | **done** |
| **M6.21** | The examples are 101: the placeholder number in the dialer hint, in the built-in **Online** status and in the docs was `666`, and it is `101` now — the peer numbers (`6661`, `6666`) and **RFC 6665** are left alone, and so is the second placeholder family (`555`) | **done** |
| **M6.22** | The calls answer themselves: one **system-wide** switch with a **timer** and an optional **SIP header** — the same answer the button makes, made only while the call is still ringing, and proved against the real stack over a UDP socket | **done** |
| **M6.23** | The other line waits: a call that is answered or dialled puts the other line of the account **on hold** — a re-INVITE with `a=sendonly` that keeps the negotiated format and its payload type — and the held row says **on hold** and **blinks**, with a **Hold** and a **Resume** button of its own | **done** |
| **M6.24** | The call is picked up: a watched extension that starts **ringing** makes the app dial the account's **pickup prefix** and the extension — `**` and `104` make `**104`, the Yealink's way — once per ring, and an account without a prefix picks nothing up | **done** |
| **M6.25** | The pickup, just in case: a PBX does not always say *ringing* — Asterisk sends `confirmed` for an extension that is ringing **while it is already in use** — so the pickup is made on **any** call a watched extension starts, once per call, and the reader learns FreeSWITCH's words (`ringing`, `seated`, `hold`, `idle`) | **done** |
| **M6.26** | The call comes back when the line is pressed: a call row that is on hold is a button, and pressing it takes the call off the hold — and the other line waits, the way it does when a call is answered | **done** |
| **M6.27** | The server's answer is on the screen: a refused call says the **code and the reason** the server gave — `404 Not Found`, `486 Busy Here` — and the number that was dialled, while a call that ended the ordinary way goes back to `Ready.` | **done** |
| **M6.28** | The app stops chasing its own calls: it never picks up **its own extension** nor a call it is already in, and a refused pickup is not sent again for that number — while a lamp that says *ringing* is tried again at the next ring | **done** |
| **M6.29** | The pickup is a **press**, not a habit: the app never dials a call nobody asked for, and a **press on a lamp that is ringing** dials the pickup number — while a free or busy lamp calls the extension as it always did | **done** |
| **M6.30** | The softphone lives in the **tray**: the window can be hidden while the app keeps its registration, its lamps and its calls — the close button hides it, the tray icon brings it back, and a **call that comes in brings the window back** | **done** |
| **M6.31** | The tray that **listens**: the tray's events are read instead of thrown away, and everything that happens while the app is out of sight happens in the app's **logic** — so a call that comes in brings the window back, the icon says what the app is doing, and **Show**, **Hide** and **Quit** do what they say | **done** |
| **M6.32** | The **call bar**: a call that comes in while the app is in the tray is said in a small window of its own — the caller, the number, the account, **Answer** and **Decline** — in the bottom right above the tray; answering brings the main window up, declining leaves the app in the tray, and the tray's tooltip names the caller | **done** |
| **M6.33** | The **tray click** and the **minimized window**: a **left** click on the tray icon brings the window back and nothing else comes up, the menu (**Show**, **Hide**, **Quit**) is on the **right** click, and a call that comes in while the window is **minimized** opens the call bar as well | **done** |
| **M6.34** | The **text messages**: the SIP `MESSAGE` of RFC 3428 in and out — a **Messages** page with the conversations, the open conversation, the composer and the unread count, the requests built by hand with the digest retry, the `200 OK` answered before the text is read, and a message that did not go out **said so** on the status line with the text left in the composer | **done** |
| **M6.35** | The **message summary**: the SIP SIMPLE half — the `message-summary` subscription of RFC 3428 with the `simple-message-summary` document read by hand, the `Messages-Waiting` header of RFC 3840 on the `REGISTER` answer, and a **messages are waiting** indicator in the panel and on the Messages page | **done** |
| M6 | Settings & polish: accounts UI, transport selection, SIP domain, outbound proxy, ringtone, the feature codes of §5.9 | the ringtone is done in M6.1 and M6.2 |
| **M7.1** | The **forwarding rule**: per account, a target and a delay (**0** = at once), every call on that account is forwarded with the `302`, and the history row says **Forwarded** and names the target — the one-off **Forward** button records the same way | **done** |
| **M7.2** | The **video session**: the `m=video` line in the offer and the answer, the second RTP stream on the call, the **video codecs** and the **video source** in the main settings, the video panel in the call page, and **H264** through `openh264` — a `501` to a video offer does not lose the call, it places it again without the picture | **done** |
| **M7.3** | *folded into M7.2* — the codec picker with no codec behind it is a lie on the screen | **done** |
| **M7.4** | The second video codec: **VP8** and **VP9**, and what a bundled FFmpeg costs | **planned** |

One milestone at a time; M3 does not start before M2 works end to end.

### Backlog — low priority

Wanted, but not next. Each item says which milestone it lands in, so
none of them is lost and none of them disturbs the order above.

| Item | Lands in | Notes |
|---|---|---|
| **One sound card for the whole application** | M6 | The C++ had **one** microphone and one speaker for the application; this build opens a pair **per call**, so two concurrent calls put two clients on the same device — which is what the Windows audio engine flags with a discontinuity. M4.5 fixed the stale call (a call whose account was unregistered); what is left is the genuine two-calls-at-once case. The fix is to open the devices once and share them, which means the media plane stops belonging to a call and belongs to the application. |
| **A lock-free hand-off to the sound card** | M6 | The playback callback now takes the shared queue **once per callback** and works on its own copy — no lock in the per-sample path. The capture side still takes one lock per 20 ms frame to hand the encoded frame to the sender, which is far better and still a lock in a real-time thread. The proper answer is a single-producer/single-consumer ring buffer with no lock at all. |
| **A timestamp-driven playout** | M5 | The proper way to absorb the difference between the peer's clock and ours without touching the pitch. Each frame is played at the time its **RTP timestamp** says, and a clock difference is absorbed by dropping or repeating a sample at the **boundary** of a frame rather than by changing the rate of the whole stream. This is what pjmedia's jitter buffer does (`pjmedia_jbuf` is frame-indexed and clock-driven). M4.4 removed the rate correction that was doing it wrongly; this replaces it properly, and it is what makes a call hold up for hours rather than minutes. |
| **Codec selection per account** | M6 | The codec list is now on the settings page and is **app-level**: the order is the offer's order, and it is kept in the settings file. What is still missing is that it should be **per account** — one account may only speak PCMU, another only PCMA. `AccountProfile` has no codec field yet, and the account editor has no control for one. |
| **Media device selection, in the main settings** | **done in M4.1** | The picker is on the settings page: the microphone and the speaker, with "System default" and the devices of the machine. The device list is read on the runtime, not on the interface thread, and the name is persisted in the settings file — the fields were already there (`media.microphone`, `media.speaker`) and the media crate reads them. |
| **Opus, as a third codec** | M6 | The next codec after G.722. It needs a pure-Rust encoder (`opus-rs`, which brings `fearless_simd` and `libm` with it), the RFC 7587 RTP framing, and — the hard part — a **third-party `codec_opus` module on the PBX**: Asterisk does not ship one, so the PBX has to be built with it before a single Opus call is possible. |
| **Expandable history, with the call time and the SIP code** | **done in M3** | The **data** was already there: the `calls` table has `duration_sec`, `sip_code` and `hangup_cause`. The UI was the missing part, and M3 has it: the history page's row shows the number, the duration, the time and the SIP status code, and expands to the full URI, the cause and the exact timestamps. |
| **NAT traversal for the media plane** | M5 | The signalling side already does what it can: the public `Contact` is learned from the `received`/`rport` the registrar echoes (RFC 3581), the binding is refreshed before it expires, and Asterisk's OPTIONS keepalive is answered. M4 bound a **real** port and the SDP names it — but it is the **local** port, and a NAT that rewrites it will break the call. At the very least the SDP has to carry the NAT-mapped port and the stack has to accept the symmetric RTP a NAT sends back from a different source port; beyond that, `rtc` 0.21.1 already ships `ice`, `stun` and `turn` as unconditional dependencies, so full ICE with host/srflx/relay candidates is available without adding a crate. |
| **Configurable, playable ring tone for incoming calls, in the main settings** | **done in M6.1, M6.2 and M6.4** | The settings page has a **RINGTONE** section: the WAV file, a preview button and two levels. The player is in the media crate (`SoundPlayer`) — the C++ reference is `RingtonePlayer`. The built-in tone is generated rather than shipped as a binary. **M6.2** made the file **per account**: the account editor has one too, and the account's own file is used for its calls. **M6.4** added the **Browse…** dialog and the **Reset** button to both, so the file is picked rather than typed — the C++'s own `FileDialog`, with its WAV filter. |
| **A generated ring tone when a call is ringing and there is no media** | **done in M6.1** | A **synthesised** tone, not a file: it starts on a `180 Ringing` that carries no SDP, so an outgoing call still rings audibly. The C++ reference is `RingbackPlayer`. |
| **Forwarding on busy, and forwarding an answered call** | M7 | The rule of M7.1 is unconditional or delayed. The busy case needs the app to know the line is busy, and the other leg to be *joined* — two RTP streams and a mixer. That is media work, not signalling work. |
| **A bridge in the app** | M7 | Two legs and one conversation: the incoming call's audio and the outgoing call's audio mixed into both. It is what a forwarded call that is answered needs, and it is what a video call with two pictures needs as well. |
| **H265** | **deferred** | Not refused — put aside for now. `x265` is GPL-2.0-or-later, and linking it makes this application GPL; decoding alone would be `libde265` (LGPL-2.1). And there is no H265 on the other end: Asterisk's video formats are JPEG, H.261, H.263, H.263+, H.264, VP8 and VP9. It comes back when there is a reason to pay for the licence and a peer that speaks it. |

**Why NAT traversal is on this list and not in M2.** In M2 the SDP named
port 4000, and nothing bound it. Against the real Asterisk the call
comes up — `200 OK` with an SDP, then the ACK — and the PBX starts
sending RTP (G.711 A-law) at that port immediately, because our offer
lists PCMU and PCMA and Asterisk picked A-law. The audio has nowhere
to land. That was the whole of the remaining media gap, and it was
M4's job, not a NAT problem in the signalling.

M4 bound a real port and the RTP now has somewhere to land. What is
left is the NAT: the port the SDP names is the local one, and a router
that rewrites it will still break the call. That is the next thing to
try against a real PBX from behind a router.

**The two ring tones are not the same thing, and the C++ has both.**
`RingtonePlayer` — the **inbound** one — plays a **WAV file**:
`src/ui/assets/ringtone.wav`, 8 kHz mono 16-bit, 6 seconds long.
Decoded, it is 2 s of tone and then 4 s of silence — the North
American cadence, with the on/off pattern baked into that one loop. It
is copied next to the binary as `share/qsoftphone/ringtone.wav` and
overridden with `audio.ringtone_file`. `RingbackPlayer` — the
**outgoing** one — **synthesises** a 440 Hz tone, 1 s on / 3 s off, at
48 kHz mono (the bundled `ringback.wav` is the same cadence as a file:
1 s of tone, then 3 s of silence), and it takes its own volume
(`audio.ringback_volume`, a separate slider from the inbound
ringtone's).

Two rules carry over from the C++ unchanged. The tone stops when the
call is answered, declined or disconnected — **and** a 60-second
watchdog caps it, because pjsip 2.14 has a path where the call is torn
down so fast that the disconnected state never reaches the UI, and
without the cap the tone would play forever. The Rust tree's default
`ringtone_volume` is 0.9 where the C++ uses 0.7; align it when the
player lands.

---

## Verified, and not

**Verified in this repository:**

* `cargo build --workspace` succeeds (rustc 1.98.1, MSVC).
* `cargo test --workspace` — 801 tests, all passing.
* `cargo clippy --workspace --all-targets -- -D warnings` is clean.
* `cargo fmt --all --check` is clean.
* `--smoke` starts the app, creates the directories, the log file and
  the database, and exits 0.
* The GUI opens a window titled `qsoftphone` and stays up.
* **The GUI opens on the light backend and works there**: it registers
  with the user's own PBX (Asterisk 22.8.0), the Busy Lamp Field
  subscriptions are accepted, the `NOTIFY`s are answered and the
  keepalives are answered — on `glow`, the default. The working set is
  **106 MB** and the idle CPU is **1.1 %** of one core, against **428 MB**
  and **6.0 %** for the wgpu/Vulkan build it replaced (same machine, same
  profile, same protocol).
* **The close button puts the app in the tray, and the app stays alive.**
  Measured on the real app: a `WM_CLOSE` to the window made it hidden and
  the process kept running, which is only possible with a live tray icon.
* **The tray's menu does what it says.** The user's own clicks, in the
  log: `action=Show` → `the window is coming back`; `action=Hide` → `the
  window is going to the tray`; `action=Quit` → `qsoftphone-rs exited
  cleanly`.
* **A call that comes in while the app is in the tray opens the call bar,
  and the app's own window stays in the tray.** A real SIP `INVITE` to the
  app's own UDP socket, the window hidden: the app answered `100 Trying`,
  the bar's window came up in the bottom right, and the app's window stayed
  hidden. Answering in the bar brings the window back — the user's own
  click, in the log: `the call bar was used action=Answer` → `the window is
  coming back`.
* **The bar opens for a minimized window too.** The window minimized for
  real (`IsIconic` true), a real `INVITE`: the bar's own window came up in
  the bottom right with `visible=True` while the app's window was
  `minimized=True`. Answering in it brings the window back **and**
  un-minimizes it — `visible=True minimized=False`.
* **The tray's left click brings the window back and raises no menu.** The
  message the shell sends on a click (`WM_USER_TRAYICON` /
  `WM_LBUTTONUP`) was delivered to the tray's own window: the log says
  `action=Show` → `the window is coming back`, and no menu window was on
  the screen. The **right** click opens the menu — **Show**, **Hide**,
  **Quit**, read off the screen — and the app's window stays where it is.
* **The icon is the colour it says it is.** The pixels of the icon in
  the notification area, read off the screen: `58,160,108` — the green
  of *ready* — and the tooltip read `qsoftphone — ready`.
* **A text message goes out to the user's own Asterisk 22.8.0**, at
  `193.178.169.164:5161`, and comes back as sent: the request carried
  `Content-Type: text/plain; charset=utf-8`, the PBX answered `401
  Unauthorized` with `realm="asterisk"`, the retry went out on the same
  Call-ID with the digest and CSeq 2, the PBX answered `200 OK`, and the
  log says `the message was sent peer=105`.
* **A message that did not go out says so, and keeps its text.** The same
  PBX answered `404 Not Found` before the user's dialplan had the
  `MESSAGE`: the log says `the message could not be sent peer=105 error=
  the server answered 404`, the status line said `The message to 105 did
  not go out: the server answered 404`, and nothing was stored.
* **A `MESSAGE` that arrives is answered and shown.** A real `MESSAGE` to
  the app's own UDP socket (`From: "Alice" <sip:6666@10.251.4.193>`,
  body `hello there`) was answered `SIP/2.0 200 OK` with a `To` tag; the
  log says `a message came in peer=6666`; the Messages page showed the
  conversation **Alice (6666)** with the message under it, and the tab
  badge read **Messages (1)**.
* **The message summary subscription goes out, with the digest.** Against
  the user's own Asterisk 22.8.0: `SUBSCRIBE sip:104@193.178.169.164:5161`
  with `Event: message-summary`, both types in the `Accept`,
  `Expires: 3600` and the public `Contact`; the PBX answered `401
  Unauthorized` with `realm="asterisk"`; the retry went out on the same
  Call-ID with the digest and CSeq 2.
* **The `simple-message-summary` document is read over a real socket.** The
  peer answers the subscription `202 Accepted`, sends a `NOTIFY` with the
  document of RFC 3428 §4.3, and the app answers it `200 OK` and
  publishes the count — `3`, and `1` urgent. A `NOTIFY` on a dialog of
  its own is not published.
* **The `Messages-Waiting` header is read.** `Messages-Waiting: yes;voice=2`
  on a `REGISTER` answer says that something is waiting; a `REGISTER`
  answer without the header says nothing.
* Account CRUD round-trips through SQLite, including the policy block.
* The config file loads, saves and round-trips; a malformed file is an
  error, not a silent reset.
* **A real REGISTER goes over a real UDP socket.** The loopback
  registrar answers `401 Unauthorized` with a `WWW-Authenticate`
  challenge; the client answers with the digest, retries with a bumped
  CSeq, and gets `200 OK`. This runs for both `algorithm=MD5` and
  `algorithm=SHA-256`.
* **The digest is verified independently of rsipstack.** The test
  computes the RFC 7616 SHA-256 and the RFC 2617 MD5 itself and
  compares against what went on the wire, so a wrong hash function or a
  wrong set of hashed strings fails the test.
* **The account id is on the log line the registration task wrote** —
  proved end to end against the loopback registrar, not just at the
  formatter.
* **An OPTIONS keepalive is answered with `200 OK` over a real
  socket** — UDP and TCP both, on a connection opened by the "server"
  side. The response mirrors the request's Via, From, To, Call-ID and
  CSeq, and carries a To tag.
* **An unimplemented method still gets an answer** (`501`), so a peer
  never waits for a timeout.
* **An account can be edited in place** — same id, same creation
  timestamp, new settings, and still exactly one account.
* The registration state reaches the UI over the channel and is shown
  in the title bar and next to the account.
* **A call goes out and comes back, over a real UDP socket.** The
  loopback peer is a hand-written registrar and call agent: it answers
  the REGISTER, rings the call, answers it and hangs up. The test proves
  the INVITE reached it, the `180 Ringing` came back as `call_ringing`,
  the `200 OK` came back as `call_answered`, and the BYE reached the
  peer.
* **The hangup is a BYE, not a forced `603`.** The test asserts the
  status code the call ended with is `200`, and that the peer saw a
  `BYE`.
* **A call that is still ringing is declined with `603`** — the third
  case of §5.5, the one rsipstack's own `hangup()` leaves alone.
* **An inbound call rings before the user does anything.** The peer
  records the `180 Ringing` it received, and the test checks it *before*
  the answer is sent — so §5.4's ordering is proved, not assumed.
* **A DTMF digit arrives as an event** (`dtmf`, with the digit), and
  **a DTMF digit sent by the app arrives at the peer as an `INFO`**
  request.
* **A blind transfer reaches the peer and the original leg is released.**
  The loopback peer answers the `REFER` with `202 Accepted` and then
  reports the progress over `NOTIFY`s; the test reads the `Refer-To` off
  the wire, waits for the progress that says the new leg is answered, and
  checks that the original call ended and that the peer saw the `BYE`.
* **An attended transfer names the consultation.** The `Refer-To` carries
  `;method=INVITE?Replaces=`, and the `Replaces` is the consultation
  dialog's Call-ID with the `@` percent-encoded **and the dialog's two
  tags** — the peer looks the dialog up by all three. The same three
  identifiers go out in the **`Replaces` header**, unescaped, because
  that is the one Asterisk reads.
* **A transfer that cannot reach its target leaves the original call
  up.** The peer ends the subscription and the body says `486` or
  `503`; the progress comes back as a failure, and no `BYE` goes out.
* **A transfer that worked is not reported as a failure.** The final
  `NOTIFY` of a successful transfer carries
  `terminated;reason=noresource`, and that reason says nothing about
  the transfer — the body says `200 OK`, and the transfer worked.
* **A feature-code transfer arrives as DTMF.** The app types
  `*2<target>#` one digit at a time, and the peer sees every digit in
  order.
* **An in-dialog request carries the public address.** The BYE's
  `Contact` names the address the registrar says it sees us at, not the
  local socket. The test runs on a machine with a VPN interface, and
  without the fix the Contact is that interface's address — exactly
  what the user's PBX showed.
* **A BYE the peer does not know still ends the call.** The peer answers
  `481 Call/Transaction Does Not Exist`, which is what a PBX does after
  a transfer: the dialog is gone, the channel is in a bridge. The call
  still ends — the BYE went out (RFC 3261 §15.1.1).
* **The transfer popup says how the attended transfer is finished.** The
  popup has the C++'s two phases: one to name a target and pick the
  method, and one — while the consultation is dialling — that says where
  the consultation is and offers **Complete transfer**.
* **A call the far end cancels ends.** The peer cancels the `INVITE` and
  answers it with `487 Request Terminated` (RFC 3261 §9.2) — what
  Asterisk does when the party that was called gives up while the call
  is still ringing. The call ends with that code, and it was never
  reported as answered.
* **The transfer popup follows the consultation.** When the consultation
  ends, the popup closes, the original leg comes off hold and the status
  line says so; and a popup that still holds a consultation which is
  over offers **neither** "Complete transfer" nor "Cancel consultation".
* **A dead consultation cannot be transferred.** The action refuses it
  with *"The consultation is over — there is nothing to transfer"*, and
  nothing goes on the wire.
* **A transfer that failed puts the original call back on the line.** The
  leg was put on hold for the consultation, so the hold comes off when
  the transfer fails — the policy that keeps the original call up is
  worth nothing if the call is left silent.
* **The transfer can be completed while the target is still ringing.** The
  loopback peer holds the call in the early state, and the REFER goes out
  against that still-ringing dialog: the `Replaces` on the wire carries the
  consultation's Call-ID **and the to-tag that came with the `180
  Ringing`**, and the transfer goes on to the answered state.
* **A consultation that has not rung cannot be transferred.** The peer
  rings late, so the dialog has no to-tag yet; the SIP layer refuses with
  `ConsultationNotNamed`, and **nothing goes on the wire** — the peer
  never saw a REFER.
* **The consultation dying after the REFER is the server's business.** The
  app says the server has the transfer, does not say the user called it
  off, and **leaves the original leg on hold** — taking it off would put
  the user's voice back on the old peer's line while the server is
  bridging.
* **The button is not live before the target rings.** The popup says
  *"The transfer can be completed once the target rings"*, and the button
  is greyed out until then.
* **A call goes out with its account's own headers.** The loopback peer
  reads the INVITE off the wire: `X-var1` is there with its value, and
  the value that was a **template** has been resolved against the call —
  `$called` is the number that was dialled and `$callerid` is the
  account's user part.
* **A header with a broken name does not go out.** A name with a space
  in it is not a header name (RFC 3261 §20) — it would split the message
  in two — so it is dropped on the way out and the good header next to
  it still goes.
* **An account with no headers sends none.** The request is the one it
  was before the account had any.
* **The account page says when a header name is not one.** The user is
  told while the account is open, not when the next call goes out.
* **The headers survive a database round trip**, and an account in a
  database from before the feature still opens — with no headers, and
  with its ringtone and everything else intact.
* **The Busy Lamp Field works on the wire.** The client subscribes to
  the `dialog` event — the test reads the `Event`, the `Accept` and the
  `Expires` off the `SUBSCRIBE` — the server answers `202 Accepted` and
  sends a `NOTIFY`, the client answers it with a `200 OK`, and the
  document in it turns into a lamp that says **busy**.
* **The peer serves the events Asterisk serves, and no others.** It
  answers `489 Bad Event` for anything but `presence` and `dialog` —
  so the test proves the client asks for a package a server can serve,
  not merely for the right string.
* **A server that does not serve the event package leaves the lamp
  dark.** It answers `489 Bad Event`, and the lamp says **unknown** —
  not *free*. A lamp that says "free" when the truth is "we stopped
  listening" is a lamp that lies.
* **A comment that looks like a dialog is not one.** The XML scanner
  reads the `state` of every `<dialog>` and nothing else: a comment
  containing `<dialog state="confirmed"/>` is not a dialog, and
  `stateful="yes"` is not `state`.
* **The state is read out of either shape.** The RFC's attribute and
  Asterisk's `<state>` child are both read, and the parser is proved
  against the **exact** document the user's Asterisk sent —
  `version="3"`, `<dialog id="105"><state>terminated</state></dialog>`
  — as well as against `early` and `confirmed` in that same shape.
* **The lamp says when the extension is not there.** The client
  subscribes to the `presence` event as well as the `dialog` one — two
  SUBSCRIBEs, two Call-IDs, two dialogs — and the peer answers the
  second with a PIDF document. A device that is gone (`closed`) makes
  the lamp say **offline**, and a device that is there (`open`) with no
  call makes it say **free**.
* **A call that is up beats the presence.** A lamp that says "offline"
  about somebody who is on a call is lying about the call, which is the
  one thing it must not do.
* **One device that is there is enough.** An address of record with two
  devices, one registered and one not, is an extension that is at its
  desk: `open` wins over `closed`.
* **The account page scrolls, and the blocks on it fold away.** The
  custom headers and the watched extensions are collapsible, and the
  form for another account is reachable: the **+ Add** button in the
  left panel opens it and scrolls the page to it, so the button that
  says "add" puts the place to add in front of the user.
* **A server that serves only one of the two events still lights the
  lamp.** It answers `489 Bad Event` for the package it does not know,
  and the lamp goes on the other one — *busy*, *ringing* and *free* all
  still work, and only *offline* is lost.
* **A partial document only changes the dialog it names.** A `full`
  document replaces everything that is known; a `partial` one changes
  one dialog and leaves the others — which is what RFC 3903 says.
* **The lamps are in the left panel, below the accounts**, and the
  account page takes the extensions to watch — one row each, with the
  extension that is watched and the number that is dialled as two
  separate fields.
* **A lamp is a button.** Pressing the extension in the panel dials the
  number the account has for it — `00101` for an extension watched as
  `101` — and an extension with no dial number dials itself.
* **An extension with no subscription is still a speed dial.** The panel
  lists what the account watches, not what it has heard about, so a
  lamp that is still grey is still a button that dials.
* **The `SUBSCRIBE` goes to the registrar's port.** The Request-URI of
  the subscription names the server the account is registered with,
  port and all — `sip:105@193.178.169.164:5161` — which is the port
  bug the user found against their own Asterisk.
* **A challenged subscription is sent again with the credentials.** The
  peer answers the first `SUBSCRIBE` with `401 Unauthorized` and a
  digest challenge; the client answers it, sends the subscription again
  with the same Call-ID and a new CSeq, and the peer — which computes
  the digest itself, the way a server does — accepts it. The lamp then
  lights up.
* **A watched extension list is read, not emptied.** An account whose
  list was written in the old format — `["105", "106"]`, before the
  dialled number became a value of its own — comes back with its
  extensions and no number of its own, rather than with nothing.
* **An incoming call rings.** The event starts the ringtone, and the test
  checks that the player is playing.
* **A call we made rings back — but only when there is nothing to hear.**
  The loopback peer answers the `INVITE` with a `180 Ringing` that carries
  no SDP, and the ringback starts. The peer answers the same way *with* an
  SDP — that is early media, and the peer's own audio is coming — and the
  test checks that the ringback does **not** start.
* **A ringing call can be redirected.** The peer calls us, the app answers
  the `INVITE` with a `302 Moved Temporarily`, and the `Contact` on it
  names the target that was asked for (`sip:200@…`), not the caller's own
  address.
* **A sound does not play for ever.** The watchdog caps every sound at a
  minute; the test uses a shorter cap and checks that the sound stops and
  that the player says it is not playing any more.
* **The settings page has the ringtone, and the page is reachable.** The
  file field, the preview button and the two levels are on the page, and
  the page scrolls — the echo test used to fall off the bottom of the
  window, and a setting that cannot be reached is a setting that does not
  exist.
* **An account can have its own ringtone.** The account's own file is
  used for its calls, an account with no file of its own falls back to
  the app's, and with neither it is the built-in tone. The account editor
  has the field, and an older database gains the column without losing
  the accounts that are already in it.
* **The ringtone file can be picked, not only typed.** The **Browse…**
  button is on the settings page and on the account editor, with the
  C++'s **Reset** beside it, and both are inside the window — a button
  off the right edge is a button nobody can click. The reset puts the
  built-in tone back.
* **A picked file lands where it was picked for.** The app's ringtone
  goes into the settings file; an account's goes into the editor, which
  is what "Save" then writes. A file that comes back for an account the
  user has since left is refused, and the status line says so.
* **A file that cannot be played is refused.** The picked file is read
  with the same reader the ringtone uses, and a file that is not a WAV
  the softphone can play never reaches the settings — the ringtone
  cannot become a file that will not ring.
* **The native dialog really opens.** On this machine (Windows), the
  COM `IFileOpenDialog` was opened from a worker thread and stayed up
  until the process ended — so the dialog is not just a call that
  returns nothing.
* **The panel follows the call that is up.** A call that has ended gives
  the panel up, a call that is answered takes it, and a call the user
  picked in the list keeps it — until that call ends.
* **The keypad sends its tones to the call that is up.** The tone goes to
  the call on the panel, not to the dead call the panel used to be stuck
  on, and the status line names the peer it was meant for.
* **A call can be held and taken off hold.** The hold is a re-INVITE
  whose SDP says `a=sendonly`; the peer answers `a=recvonly` and stops
  sending, and the re-offer names the codec that was negotiated and
  nothing else.
* **The transfer popup says the original call is on hold.** A leg that
  goes quiet without saying why looks like a fault.
* **The page does not jump when the levels move.** The diagnosis under
  the meters gets a space of its own that does not change size, so the
  buttons under it never move.
* **The answer names a codec the offer listed.** The loopback peer
  offers G.711 A-law and telephone-event — the offer Asterisk sends —
  and the test reads the `200 OK` off the wire and checks that it says
  PCMA and not PCMU. This is the bug that made Asterisk hang up on
  every answered call.
* **The incoming-call modal cannot be dismissed.** The UI is driven
  headlessly (egui lays the widgets out without a window): Esc and a
  click outside the modal are fed in, and the modal is still up
  afterwards. Answering or ending the call closes it.
* **The window opens on the call page, and a call brings it forward.**
  Both are tests, not intentions.
* **A call placed from the UI thread does not take the app down.** The
  test places the call from a thread that is *not* inside the tokio
  runtime — the same situation the egui UI thread is in — because a
  `#[tokio::test]` would run inside the runtime and hide the bug. See
  "The UI thread is not on the runtime" below.
* **A challenged INVITE is answered with the account's digest.** The
  loopback peer answers the first INVITE with `401 Unauthorized` and a
  `WWW-Authenticate` challenge; the client retries with an
  `Authorization` header, and the test verifies the digest against the
  account's password with rsipstack's own verifier.
* **A finished call lands in the database.** The test drives the
  events — the call comes in, it is answered, it ends — and then waits
  for the history worker to write the row and answer with it. The row
  is checked against §5.3: the peer is `6666`, the URI is
  `sip:6666@sip.example.com`, the direction is incoming, the call is
  answered and the SIP code is `200`.
* **An unanswered incoming call is stored as missed**, and a call that
  was answered is not.
* **A redial dials the dialled number.** The test builds the row the
  way a DID-forwarded call makes it — the remote party is the PBX, the
  dialled number is the customer — and asserts that the redial targets
  `6666` and not `asterisk`. (M4.1 added the incoming case: a call
  from 6661 to 104 is called back on 6661.)
* **The search finds what it should.** Case-insensitively over the
  number, the URI and the name; "486" finds the busy call by its SIP
  code; the direction chips narrow it; and a `%` in the search is a
  literal, not a wildcard.
* **A database written by the old schema still takes the account's
  UUID.** There are databases on disk with `account_id INTEGER`; the
  test opens one, writes a row and reads it back.
* **Audio goes from one session to another over a real UDP socket.** Two
  media sessions, each with a bound port, each pointed at the other: a
  G.711 frame queued on one comes out of the other's inbound queue,
  decoded, and within the quantisation error of G.711.
* **Every G.711 byte survives a round trip.** All 256 µ-law codes and
  all 256 A-law codes, through the encoder and the decoder, exactly.
* **A muted microphone still sends, and the peer hears silence.** The
  RTP clock keeps moving: five muted frames arrive as five frames.
* **The SDP names a port that is bound.** The media session's port is
  the one in the offer, and the two sessions in the loopback test are
  on different ports.
* **The peer's answer is read correctly.** The codec it chose, the
  payload type it put that codec on (including a dynamic one), the
  address and the port it listens on.
* **The media session can be stopped.** The test stops it and checks
  that nothing more arrives — and that the process still exits, which
  is how the sending thread's condvar bug was found.
* **The whole call page fits the window.** The headless frame is
  given the size the app opens at, and the test checks that the
  dialer, the call button and the call list are all on the screen. A
  row that is culled is a button the user cannot press — and the
  earlier headless tests never saw the page at all, because without a
  screen rect egui lays the central panel out with no height and drops
  everything below the first row.
* **The codec picker is not on the call page.** The headless frame of
  the call page does not contain the word "Codec" any more.
* **The settings page holds the codecs and the sound card.** The
  headless frame contains the codec list — including G.722 — the
  microphone and the speaker pickers, and the test sound button.
* **The codecs can be reordered, taken out and put back.** The order
  reaches the call layer, and the last codec cannot be turned off: a
  call with no codec has no media at all.
* **G.722 is byte-exact with the reference implementation.** Encoding
  the reference PCM and decoding the reference stream — the vectors
  that ship with `sippy/libg722`, the code lineage Asterisk's
  `codec_g722.c` runs — both reproduce the published SHA-256 digests.
  See [M4.1](#m41--codecs-the-sound-card-and-the-redial).
* **A G.722 frame goes from one session to the other** over a real UDP
  socket: 320 samples in, 160 bytes on the wire, 320 samples out on
  the other side.
* **The G.722 round trip keeps the speech.** 41–60 dB of
  signal-to-noise on a tone, once the 22-sample group delay of the
  synthesis filter is accounted for.
* **A muted wideband microphone sends silence too.** G.722 has no
  fixed silence code, so the silence is whatever the encoder makes of
  a frame of zeros — and it is quiet.
* **An incoming call redials the caller.** A call from 6661 to 104 is
  called back on 6661, and an outgoing call is still called back on
  the number that was dialled.
* **The test sound is played off the interface thread.** The button
  starts the work on the runtime, and the answer comes back on a
  channel — whether the tone played or the machine has no speaker.
* **The playout is continuous.** The peer sends a frame every 20 ms and
  the card takes 10 ms at a time; the test plays ten frames that way
  and checks that the sound never stops for more than the resampler's
  first sample. The test fails with the priming removed — the playout
  starts after 0 samples — so it is the buffer, not the test, that
  makes the sound whole.
* **The playout waits for the buffer to fill** before it starts, and
  it does not stop again when the buffer runs low.
* **The jitter buffer puts a late frame back in its place**, notices a
  frame that never arrives, throws away a frame that is too late to be
  of use, and does not grow without bound.
* **A late frame is waited for, not concealed.** The playout keeps the
  slack in the buffer while there is slack, and a frame that turns up
  late is decoded like any other.
* **A lost frame is concealed, and a peer that stops sending is not.**
  The first is tested with a frame that never arrives while the peer
  keeps sending; the second with a peer that sends one frame and then
  stops, which produces no audio at all.
* **A lost frame does not derail the G.722 decoder.** The signal-to-
  noise on the frames after the loss climbs from 13.8 dB to 31.7 dB as
  the decoder catches up.
* **The G.722 concealment cannot run away.** A frame of zeros and a
  repeated loud frame both reach full scale; the byte this build uses
  stays bounded over eight consecutive concealments.
* **The playout does not touch the pitch.** A 400 Hz sine through the
  whole path — codec, jitter buffer, decoder, queue, resampler, a
  simulated 48 kHz stereo card — comes out with a **purity of 1.000**:
  all of the energy is at the frequency it went in at. The pitch does
  not move: measured second by second, the dominant frequency stays
  within 1 Hz of 400 Hz. With M4.2's rate correction put back, the
  purity falls to **0.17** and the pitch wanders to 400.5 Hz. That
  measurement is the bug, and it is what the "dithering" was.
* **The buffer absorbs the difference between the two clocks.** A
  simulation of a peer that is 0.125 % slow — what two independent
  sound cards do to each other — runs for thirty seconds with no
  underrun, and a peer that is that fast does not make the delay run
  away either.
* **The audio survives a jittery and lossy peer.** One frame in fifty
  lost, with packets arriving early and late: less than 5 % silence
  and a purity above 0.95.
* **A stereo card gets one value per frame.** The interleaving is
  checked directly — left, right, left, right, and every channel of a
  frame gets the same value.
* **A stereo card plays the audio at the right speed.** The whole
  path, with a 48 kHz stereo device and a peer that sends a frame
  every 20 ms: the playout never runs dry. With the old code it ran
  dry **44,876 times out of 48,000 samples** — 94 % of the time.
  That measurement is the bug: it is why the sound was a dither
  rather than merely fast, and why a jitter buffer could not save it.
* **There is no energy at twice the frequency.** A playout running at
  double speed puts a second harmonic where there should be none; the
  fidelity test looks for it and does not find it.
* **The sound card's callback takes the queue once.** A whole
  callback's worth of samples, and exactly **one** take of the shared
  queue: the per-sample path has no lock in it at all. This is the
  discipline a real-time thread has to keep — a lock there is a kernel
  wait, and a kernel wait is a buffer overrun.
* **Unregistering in the middle of a call ends the call.** The
  account's session is closed: its token is cancelled, its media is
  stopped, the sound card is closed, and the interface is told the call
  ended. The call does not sit on the screen as a stale one.
* **Closing a session stops its media.** The media of a call is not
  running any more after the account is closed — checked on the
  transport, so the test never opens a microphone on the machine it
  runs on.
* **A hole in the call is counted.** A playout that runs dry is
  counted, so that the log says whether the sound was continuous or
  broken — and a call now says what its media did when it stops:
  frames received, frames concealed, samples of silence played.
* **A call with no microphone still sends.** The RTP clock is what
  tells the peer the call is alive, and a peer that sees an empty
  stream hangs up. With no microphone there is no capture side, so the
  sender makes the silence itself, on the frame clock, through the
  codec's own encoder — which keeps a stateful codec (G.722) in step
  with the decoder at the other end. The silence is µ-law's `0xFF`.
* **The clock keeps running.** Not one frame: five, in half a second,
  with nothing pushed by the test. The frames arrive on their own.
* **The default device is tried first**, and a device the user asked
  for by name is the **only** one tried — opening a different
  microphone without saying so would be worse than useless.
* **The redial is in the history row**, without expanding it, and it
  dials the caller back for an incoming call and the dialled number
  for an outgoing one.
* **The history rows have a legend.** The arrow, the colours and the
  bare number are all explained, and the colours come from the same
  place as the labels, so the key and the rows cannot drift apart.
* **A remote session is recognised and explained.** The notice says
  what a remote session is, where the switch for the microphone is, and
  that the call still works.
* **The history is a table with a header.** The headless frame of the
  history page has a `dir`, `Number`, `Duration`, `Time`, `code` and
  `status` column, side by side, in that order — and the row's number
  is under the "Number" column and below the header. The header is
  there even when the history is empty.
* **A call that lasted twenty seconds does not read as if it started
  and ended at the same time.** The stamp carries the seconds, and the
  test compares the two stamps of a call 22 seconds long.
* **A hung-up call leaves the status line at "Ready."** The status line
  used to stay on "Hanging up…" for ever.
* **The dialpad is on the call page**, it is not on the other pages, it
  dials the number when the app is idle, and the same key sends a tone
  during a call.
* **The build's own bookkeeping is not on the screen.** "M5 — settings"
  is gone from every page.
* **The dialpad is in the middle of the call page.** The headless frame
  puts the keypad between the number and the calls list, and the keypad
  is centred in the page's content area — not in the header, and not
  under the accounts panel.
* **The app asks to be drawn again.** egui only draws when something
  asks it to, and everything that changes in this app arrives from
  outside egui: the headless frame asks for a repaint, and the test
  fails if it does not. This is what made the window look slow.
* **The first frame is timed.** The app logs how long it took to get
  there — 49 ms on this machine — so "it starts slowly" can be checked
  against a number.
* **The echo test is on the settings page**, it says that it plays the
  microphone, and it **will not run during a call** — the sound card is
  a shared resource, and a second client on one endpoint is what makes
  cpal report an overrun. It **runs again as soon as the call is over**:
  a call that has ended has given the card back, and the card is free
  before the app is even told the call is gone.
* **The echo test reports what it heard and which devices it used**, and
  it distinguishes "the microphone sent nothing" from "the microphone was
  silent" from "your voice came in".
* **The echo test does not sit at "Listening…" for ever.** If the sound
  card never answers, the test is given up on and says so.
* **The echo test's queue keeps its bound and remembers its peak** — two
  seconds of samples at most, and the loudest sample that came in.
* **The echo test works on the real sound card.** The real function was
  run against this machine's microphone: 240,128 samples in five
  seconds, which is exactly the microphone's rate, and the peak was the
  room's noise floor. The capture half is proven on hardware.
* **The echo test publishes a live level.** The capture callback hands
  the level of the last callback to the caller — measured on the real
  sound card, 176 updates in four seconds — and the level meter shows
  it.
* **The echo report says the level in decibels.** "The microphone was
  silent" and "the microphone heard a whisper at -58 dB" are the same
  word and completely different problems; only the number tells them
  apart.
* **The echo test warns about a headphone speaker.** A headphone jack
  with nothing plugged into it is the commonest reason a test is
  silent.
* **The frames that went out are counted**, and the silence the sender
  had to make for itself is counted separately.
* **The call page holds only the calls that are up.** A call leaves the
  list when it is hung up.
* **The details of a history row are under that row.** The details used
  to be drawn below the **whole table**, which put them off the screen in
  a history of any length. The test expands the first row of a
  three-row history and checks that the details are above the second
  row — and the test fails if they are moved back below the table.
* **The button that opens the details is on the page.** The table used
  to be sized against `ui.available_width()`, which inside the scroll
  area runs past the edge of the window, so in a 716-point window the
  "Details" button was outside it. The table is now measured against the
  clip rectangle, and the test checks the button is on the screen.
* **The history's columns line up.** The row's number is under the
  "Number" header — the same x — and every column of the header is to
  the right of the one before it.
* **The call row says where the silence is.** The row carries the peer's
  level as it is now, the three peaks in decibels, and a sentence that
  names the place the silence is in: the microphone is muted, the speaker
  is muted, the peer is sending silence, the peer is sending something
  too quiet to hear, the sound card is not playing it, or the microphone
  picked up nothing.
* **A line that carried a beep and then went quiet is called quiet.** The
  peer is judged on the level now and not on the peak — a peak of -15 dB
  from the first second of a call does not make the rest of it audible.
* **The meter's number is given room in the layout.** It used to be
  painted outside the space the bar was given, and it landed on top of
  the text after it. The test reads both boxes out of the frame and
  checks that they do not overlap — and it fails if the number is put
  back where it was.
* **The levels are measured where it matters.** The peak of what the peer
  sent is measured on the **decoded** audio, the microphone's peak on
  the captured frame, and the speaker's peak on the samples **after** the
  gain and the resampler — which is the number that says whether the
  sound card was given anything at all.

**Verified against a real Asterisk:**

* **The REGISTER works against Asterisk PBX 22.8.0.** The registrar
  answers `401 Unauthorized` with
  `WWW-Authenticate: Digest realm="asterisk", …, algorithm=MD5, qop="auth"`,
  the client answers with the digest, and Asterisk replies `200 OK` with
  `Contact: <sip:104@181.28.198.57:…>;expires=299`.
* **An outbound INVITE reaches Asterisk, survives its challenge and is
  answered.** Asterisk challenges the INVITE with `401` exactly as it
  challenges the REGISTER; the client retries with the
  `Authorization` header, and Asterisk answers with a status code
  (`404 Not Found` for a SIP user that does not exist — the probe
  dialled a user that cannot exist, so nothing could ring).
* The INVITE carries the **public** Contact —
  `<sip:104@181.28.198.57:…>` — learned from the `received` and `rport`
  parameters the registrar echoes back, and the Request-URI keeps the
  registrar's port.
* **A call to the user's own extension is answered, and carries audio.**
  The call comes up on G.722 (`200 OK`, payload type 9), RTP flows both
  ways, and the media stops with `received=504 sent=663 concealed=312`.
  The audio is **quiet**, and that is now measured rather than guessed:
  the peer's payload decodes to -23 dBFS RMS for the first 400 ms and
  -45 … -66 dBFS after it, while our side delivers the peer's audio to
  the sound card at -16.7 dBFS — exactly the peer's peak times the 0.8
  speaker gain. See [M4.11](#m411--where-the-silence-is).
* **The codec we use is the one we prefer.** Measured against the
  user's own Asterisk: the offer says `RTP/AVP 8 9 0` (PCMA first) and
  the answer says `RTP/AVP 9 8 0` (G.722 first). Before M4.12 the
  answer won, and every call was G.722. Now the offer's preference
  wins, and the same call comes up as **PCMA, payload type 8**.
* **Our RTP on the wire is textbook.** A dump of every packet over a
  twenty-second call: fifty frames a second, the sequence number up by
  one every time, the timestamp up by 160, a hundred and sixty byte
  payload, **zero** gaps.
* **The frames the peer never sent are counted, and told apart from the
  ones we hid.** A call on the user's PBX ends with `received=829
  sent=1050 lost=206 concealed=233`: 206 frames never arrived, and the
  233 concealed are the gaps that had to be filled — the two numbers
  are not the same thing.
* **The clock runs at fifty frames a second with no microphone.** The
  test measures the rate over a second and asks for at least forty: a
  sender that waits twenty milliseconds between the frames runs at
  thirty-one on Windows, and it did.
* **The user's own capture, read packet by packet.** Both calls in it —
  this app's and MicroSIP's — have **zero** sequence gaps in both
  directions, and the audio that comes back is a faithful copy of the
  audio that was sent (`incoming_peak=0.19140625` against
  `outgoing_peak=0.19102521` for this app's call). See
  [M4.13](#m413--the-two-captures-side-by-side).
* **The marker bit marks a talkspurt, and only a talkspurt.** The test
  reads the bit off the wire: it is set on the first packet of a stream
  and on the first packet after a silence, and on no other packet.
* **The microphone gain is applied to the samples.** The test measures
  the frame the microphone produced: half the gain is half the voice,
  and four times the gain is four times the voice.
* **The knobs are where they should be.** The call page has the two
  knobs next to the mute buttons, and the settings page has the volume
  every call starts with — and the knob is in decibels, because a gain
  on its own means nothing to a user.
* **A hold is a re-INVITE, and the peer sees it.** The loopback peer
  records the re-INVITE: its SDP says `a=sendonly`, and it names the
  format the call was set up with — `a=rtpmap:8 PCMA/8000`, the
  negotiated payload type and not the codec's own. The hold comes off
  with `a=sendrecv`, and the interface is told about both.
* **A call the account forwards is moved on, and never answered.** Over a
  real UDP socket: the `180 Ringing` goes out, the `302 Moved
  Temporarily` follows with `Contact: sip:200@example.com` in it, and no
  `200 OK` goes out at all. A rule with a delay waits first — half a
  second into a one-second delay there is still no `302` — and an
  account with no rule keeps the call ringing. The history row of the
  call says **Forwarded** and names the number it went to.
* **The user's own Asterisk 22.8.0 moved a call on, by the rule.** The
  PBX's own INVITE for extension 104 — `From: <sip:6666@193.178.169.164>`,
  `CSeq: 4012` — came in while the account's rule said 105: the app
  answered `100 Trying`, then `180 Ringing`, then **`302 Moved
  Temporarily`** with `Contact: <sip:105@193.178.169.164:5161>` — and the
  **PBX acknowledged it**, so the move was the server's, not the app's.
  The log says `the call was forwarded by the rule`.
* **The forwarded call is in the user's own history, and it says
  Forwarded.** The row in the app's own database: `incoming`, the caller
  `6666`, `sip_code` **302**, `answered` false, `forwarded_to` **105**,
  the cause *302 Moved Temporarily*. The history page shows the amber
  **Forwarded** badge — and, in the row's details, **Forwarded to: 105**.
  The call is not in the calls list any more: it is over.
* **The picture goes over a real UDP socket.** Two video sessions on the
  loopback, a frame pushed into one and taken out of the other: the frame
  came back at the size it was sent, and the two halves of the test
  pattern were still two halves. H.264 is lossy, so the bytes are not the
  same — the picture is.
* **The offer and the answer carry the video line.** The `m=video` line
  names the port that is **bound** — a port that is named but not bound is
  a port the peer's picture disappears into — and the answer to an offer
  with no picture has no picture in it, byte for byte the audio-only
  answer.
* **A `501` to a video offer does not lose the call.** The loopback peer
  refuses the picture with `501 Not Implemented`, and the app places the
  call again without it and is answered: the first offer carried
  `m=video`, the second did not, and the call that came up was a call.
* **A call that carries a picture is answered with one.** The peer offers
  H.264, and the answer names the codec and the peer's own payload type.
* **A keyframe every two seconds**, and it carries the sequence parameter
  set and the picture parameter set with it — so a peer that joined the
  call late is back in the picture.
* **The parameter sets of the peer reach the decoder.** The peer puts them
  in its SDP and sends the picture without them, and the picture comes
  back — proved over the loopback and over the SIP layer, where the offer
  is read and the sets are handed to the decoder in front of the first
  picture.
* **The settings carry the switch, the camera and the codec list**, and
  they reach the call layer and the settings file — a copy that is not the
  one the user has just changed is a copy that offers the old picture.
* **The picture reaches the screen.** The frame becomes a texture, and the
  same frame keeps the same texture from one frame to the next.

**Not verified:**

* **The picture is not proved through the user's own server.** The offer
  with the picture in it was sent to that server and **accepted**: `100
  Trying` → `180 Ringing`, and on a later call `200 OK` with a video
  address of its own (`remote=Some("193.178.169.164:50428")`). What has
  **not** been done is a call through that server to a peer that *shows* a
  picture: there was no video-capable phone at the far end of it. The
  frame going over the wire and coming back is proved against the
  **loopback peer** — two video sessions on a real UDP socket, the picture
  encoded, packetised, sent, taken apart and decoded — and, live, against
  a peer on this machine with the **real camera**: 138 frames sent, 138
  decoded back. The camera half is proved against the **real camera** on
  this machine. **H265** is put aside rather than dropped, and the reasons
  are written down in the milestone.

* **A message the PBX sends to the app has not been seen arriving.** The
  app's own direction is proved both ways: the outgoing `MESSAGE` reaches
  the user's Asterisk 22.8.0 and is answered `200 OK`, and an incoming
  `MESSAGE` to the app's own UDP socket is answered `200 OK` and shown on
  the Messages page. What the **PBX** does with a message it is asked to
  deliver is its own business, and on this PBX it does not: the
  `MessageSend` in the user's own dialplan fails with `res_pjsip_messaging:
  Could not find endpoint 'pjsip:104@193.178.169.164'` — the provider PBX
  cannot resolve the app's AOR back to an endpoint, because the app
  registers behind a NAT and the registrar reports the address the NAT
  has. Nothing in the app can change that; what it takes is a
  `MessageSend` target the PBX can resolve, or a `rewrite_contact` on the
  endpoint that points at the app.
* **The message summary has not been seen served by the user's PBX.** The
  app's side is complete and proved: the `message-summary` subscription
  goes out after the registration, the digest is answered on the same
  Call-ID, the `simple-message-summary` document is read over a real
  socket, the `Messages-Waiting` header is read, and the indicator is on
  the panel and on the Messages page. What the user's own Asterisk
  answers is **`404 Not Found`** — and in Asterisk's own code
  (`res_pjsip_mwi.c`, `mwi_new_subscribe`) that is the answer for an AoR
  that has **no `mailboxes` configured**, or for an AoR the server does
  not have. The MWI of Asterisk is the count of a **mailbox**: an
  account with no mailbox has nothing to report and cannot be asked.
  The same is true of the header — the registrar sends
  `Messages-Waiting` when the account has a mailbox, and this one sends
  no such header at all. What is wanted from the user's side is a
  `mailboxes` on the AoR and the two modules that serve the package
  (`res_pjsip_mwi` and `res_pjsip_mwi_body_generator`).
* **The `Accept` of the summary subscription is the server's type as well
  as the RFC's.** Asterisk registers its body generator under
  `application/simple-message-summary` and compares it **exactly**, so a
  subscription that asks only for the RFC's `+xml` type finds no
  generator and is answered `489 Bad Event`. Both are named now, and the
  server's answer changed from `489` to `404` — a different code, in a
  different place, and the right one to be in.

* **The custom headers have not been seen on a real PBX.** The headers
  are proved on the wire against the peer in this repository — the
  INVITE carries them, the templates are resolved against the call, and
  a broken name is dropped. What has not been tried is the user's own
  Asterisk reading a header it was configured to read, which is the
  only thing that proves the *names* are the ones the PBX expects.
* **The Busy Lamp Field now reaches the real Asterisk — but a lamp that
  changes colour has not been watched.** The user's own Asterisk 22.8.0
  was reached end to end: the `SUBSCRIBE` went to the registrar's
  **port**, the `401` was answered with the account's digest, the retry
  took the **same Call-ID** and was answered `202 Accepted`, and the
  server has been sending `NOTIFY` documents ever since. The first lamp
  did not move, and the reason was in the document rather than in the
  wire: Asterisk puts the state in the **text** of a `<state>` child
  and the reader only knew the RFC's attribute, so every `NOTIFY` was
  logged as `state=Available` and the lamp stayed green. Both shapes
  are read now, and the parser is proved against the exact document the
  server sent — but the thing still owed is a **watched** state change:
  extension 105 going to `confirmed` and the lamp going red on the
  user's screen. On the server side that wants
  `res_pjsip_exten_state` and `res_pjsip_dialog_info_body_generator`
  loaded, and a **hint** for the watched extension in `extensions.conf`
  — without a hint the state is *unavailable* whatever the server
  sends.
* **The `presence` subscription has not been seen against the real
  Asterisk.** It is the one that answers *offline*, and it is proved
  against the peer in this repository — two SUBSCRIBEs, two Call-IDs,
  a PIDF document, and a lamp that says **offline**. What has not been
  run is the user's own server serving it: MicroSIP's capture proves
  the server *can* serve `presence` (`<basic>open</basic>` for the
  watched extension), so what is wanted from the next run is a
  `NOTIFY` with `Event: presence` on the wire, and — for the lamp to
  say anything at all — `res_pjsip_exten_state` loaded and a **hint**
  for the watched extension in `extensions.conf`.
* **The pickup has no feature code on the user's own Asterisk yet.** The app
  dials the account's prefix and the extension — `*8` and `105` make
  `*8105` — when the lamp is **pressed** (M6.29), and the server answers
  `404 Not Found`, because `extensions.conf` has no rule for it. What the
  server needs is a **directed pickup**, something like `exten => _**X!,1,Dial(PJSIP/${EXTEN:2},30)`
  (or `_*8X!` for the `*8` prefix), and what the app owes is the **error on
  the screen** — which M6.27 gives it, and which is the only half of this
  the app can do alone. An app cannot make a server answer for a number the
  server does not know.
* **No third-party softphone has been called.** The calls in the test
  suite were made against the hand-written peer in this repository; the
  Asterisk run above ended in a `404`. The SIP messages on the wire are
  the real ones, but no call has yet been *answered* by a peer this
  repository did not write.
* **A call has now been made and listened to, and it was silent.** The
  user placed calls from this build to their own Asterisk extension,
  answered them, and reported **"no sound"**. The call is answered, RTP
  flows both ways, and the numbers say the line is quiet: the peer's
  payload is -45 … -66 dBFS after the first 400 ms, while our side hands
  the sound card -16.7 dBFS. The later capture settles the other
  direction: our own outgoing stream in that call carried real speech
  (peak 0.19) and the PBX sent it back at the same level. What is *not*
  yet proved by a human ear is what the far end hears from us. The call
  row shows all three numbers while the call is up, so the next call
  answers the question without an argument with a log. See
  [M4.11](#m411--where-the-silence-is).
* **The echo comes back clean, and the pcap says why.** The user's report
  was that the echo from their Asterisk echo extension arrives garbled,
  while MicroSIP on the same machine and the same PBX gets a loud, clean
  one. The cause was measured and fixed in
  [M4.12](#m412--the-codec-the-peer-chose-and-the-frames-that-never-came):
  this app was being pushed onto **G.722**, whose decoder cannot survive
  a lost frame. The user's own capture has now settled the rest — see
  [M4.13](#m413--the-two-captures-side-by-side): **not one frame was
  lost in either direction**, in either call, and the returned audio is
  a faithful copy of what was sent. What is left is the marker bit,
  which is fixed and proved by the tests.
* **The user's microphone is silent in every measurement this machine
  made, and loud in the user's own.** The levels say `you=0.0015`, about
  -56 dBFS — every measurement of the microphone was taken with nobody
  at the machine. The user's capture, taken with somebody at the
  machine, has our outgoing stream at peak 0.19 with speech in it, and
  the PBX sends it back at the same level. What the machine cannot see
  is the microphone's own state: whether it is muted in Windows, or the
  machine picked the wrong device, or the room was simply quiet.
* **The volume knobs have not been heard by a user.** The gain is
  proved by the tests — half the gain is half the voice — and the knobs
  are on the pages, but nobody has turned one up on a real call yet, so
  what the peer hears with the preamp at +12 dB is a question the
  numbers answer and the ear has not.
* **The stale call has been proved by reading the code, not by
  hearing it.** The chain is in [M4.5](#m45--the-stale-call-and-the-real-time-callback)
  and every link is checkable: the media was only ever released by the
  dialog's `Terminated` state, unregistering never produces that state,
  and the registry's `remove` — the one function that closes a session
  properly — had no caller outside a test. What has *not* been done is
  to watch a call be unregistered and then watch the next call open
  the device cleanly. **That is the one thing to check on the next
  call**, and the log now says what happened:
  `the call's media stopped received=… concealed=… underruns=…`.
* **The transfer has not been made to a real PBX.** The `REFER`, the
  `NOTIFY` progress and the release of the original leg are all proved
  against the hand-written peer in this repository, over a real socket.
  What has not been tried is the user's own Asterisk: the attended
  transfer failed there because the `Replaces` named the dialog by its
  Call-ID alone, and a PBX that matches a dialog by its tags cannot find
  it that way. The `Replaces` now carries the tags as well — whether
  Asterisk takes it is the open question, and it is the one to check on
  the next call with a second extension.
* **The attended transfer against the user's Asterisk said "no route to
  target" — and M6.3 says why.** The user's own log (21:25 and 21:26 on
  2026-11-09) has the whole exchange: the consultation was answered, the
  `REFER` went out, Asterisk answered `202 Accepted` and then two
  `NOTIFY`s, the last one `terminated;reason=noresource`, and it took
  the consultation down. "No route to target" is Asterisk saying it
  could not find the dialog — and it could not, because the dialog was
  named as a **URI parameter** and Asterisk reads the **`Replaces`
  header**. The header now goes out as well (M6.3). Whether Asterisk
  then bridges the way the user expects is the open question, and it
  needs the next call with a second extension.
* **The consultation dying has not been seen against the real PBX.** The
  app's reaction to it — the popup closing, the original leg coming off
  hold — is proved against the peer in this repository, which cancels the
  `INVITE` and answers it with `487` the way Asterisk does when the
  party that was called gives up while the call is still ringing. What
  the user's PBX does in that moment is not known from the log: the
  `BYE` in it came **after** the `REFER`, so the consultation died
  because the transfer failed rather than because the target hung up.
* **The attended transfer has not been seen through yet.** Against the
  user's Asterisk the `Replaces` was accepted — the dialog was found,
  and Asterisk put the transfer in motion — but the progress never came
  back: the NOTIFYs went to the private address in the Contact, so the
  app never learned the transfer had worked and never released the
  original leg. That is the Contact fix above. What the next call with
  a second extension will show is whether the far end is bridged the
  way the user expects — that is a question about the PBX's dialplan,
  not about the app.
* **The transfer completed while the target rings has not been seen
  against a real PBX.** The user's own Asterisk never sends a `180
  Ringing`: it answers `100 Trying` and then `200 OK`, so the
  consultation goes from *dialling* straight to *answered* and the
  window in which the button could be pressed early does not exist
  there. The feature is proved against the peer in this repository,
  which holds the call in the early state — but a PBX that rings and
  then **answers after the REFER has already gone out** is the case
  that has not been run, and that is the case the user asked for.
* **The hold has not been seen against the real PBX.** The re-INVITE with
  `a=sendonly`, the negotiated format and the `CallOnHold` /
  `CallResumed` events are all proved against the peer in this
  repository, over a real socket: the peer receives the re-INVITE and
  the hold comes off with `a=sendrecv`. What the user's own Asterisk
  makes of a re-INVITE that names **one** format is not known, and
  neither is the silence at the far end — which is the thing the user
  will hear.
* **The pickup has not been seen against the real PBX.** The number that
  is dialled — the prefix and the extension — is proved, and the lamp
  that says *ringing* is the same `NOTIFY` the lamps have always been
  read from. What has not been tried is the user's own Asterisk with a
  `**` feature code in its dialplan: what the server does with `**104`
  is the one thing that decides whether the pickup works. The reason
  the pickup did **not** go out is now known — Asterisk reports a call
  that is ringing while the extension is in use as `confirmed`, and the
  pickup was waiting for `early` (M6.25) — but the dialplan half is
  still the user's to write. What the app does now is press the lamp
  and dial the number (M6.29), and say what the server answered
  (M6.27).
* **The ringtone and the ringback have not been heard.** The tones are
  made, the WAV is read and the decision is tested — and the sound
  itself has not been through a speaker, because no call has rung yet:
  see the next bullet. The cadences are the C++'s (440 + 480 Hz, two
  seconds on and four off; 440 Hz, one second on and three off), and the
  file reader is proved against WAVs the test writes itself. The test
  suite uses a **silent** player, so a run does not beep through every
  test; the machine's own card (a Realtek headphone output) was found by
  the media crate when it was called live.
* **The user's own Asterisk answers at once, so it cannot ring.** A live
  call to extension 104 came back `100 Trying` and then `200 OK` — no
  `180 Ringing` at all — and extension 559 (the echo extension) is the
  same. Two consequences: the **ringback** cannot be exercised against
  this PBX, because a PBX that answers at once never rings, and the
  **redirect** cannot be exercised either, because a redirect needs an
  *inbound* call and the only client on this machine is this app. Both
  need a phone that calls 104, or a second extension that rings.
* **The redirect has not been tried against the real Asterisk.** The `302`
  and its `Contact` are proved against the hand-written peer, over a real
  socket. What Asterisk does with a `302` — whether it follows the
  `Contact`, and what the caller's phone sees — is a question about the
  PBX, and it is the one to check on the next inbound call.
* **The remote session has not been tested against one.** This machine
  is at the console, so `GetSystemMetrics(SM_REMOTESESSION)` returns
  false here and the notice is exercised by a test that forces it on.
  What the redirected endpoint does is the operating system's
  business; what this build had wrong — sending *nothing* when there
  is no microphone — is fixed and proved on the loopback.
* **The failing call's pcap is not on this machine.** The report was
  that the raw pcap plays cleanly and the softphone does not, which
  proves the payloads are good; but the capture itself has not been
  replayed through this build's path, so the real stream's loss and its
  clock offset have not been measured. It is not needed to check the
  next call — the call's own numbers are now in the log — but it would
  settle the clock question: the RTP timestamps against the arrival
  times give the clock difference directly, and the sequence numbers
  give the loss.
* **G.722 has not been talked to a PBX.** The codec is proved
  byte-exact against the reference implementation Asterisk uses — the
  published SHA-256 digests of the `sippy/libg722` vectors both match
  — but no call has yet been made with `allow=g722` on the PJSIP
  endpoint and listened to. That is the one thing left to try.
* **The test sound has not been heard either.** It is played on the
  runtime and the result comes back, but a locked desktop has no
  speaker to play it on.
* **The echo test has been heard — by the user, on this machine.** After
  M4.9 the user pressed the "Echo test" button and reported **"Sound
  works"**, which is the one thing the numbers could not say: the
  capture half is proved on the real sound card (the real function was
  run against the real microphone and took 240,128 samples in five
  seconds, which is exactly the microphone's rate, with the peak at the
  room's noise floor — −48 dBFS to −67 dBFS, depending on the moment),
  and the playback half now has a human ear behind it. What it does
  **not** prove is a call: the echo test is a loopback through the
  sound card, not an RTP session to a peer.
* **The microphone has been heard — by the user, through the echo test.**
  "I hear myself" is the microphone working: the capture side picks the
  user up and the playback side plays it back. What a call cannot yet
  show is what the **far end** hears: the microphone measured
  -38 … -54 dBFS in the automated runs, which is a room with nobody in
  it.
* **The media has not been tested against a NAT.** The SDP advertises
  the public address, but the RTP port is the local one, and a NAT
  that rewrites it will break the call. This is the first thing to
  check when the app is run against a real PBX from behind a router.
* The GUI has been started and its window photographed, so the layout
  is as it is shown above. It has not been reviewed by a human at
  normal resolution — this machine's desktop was locked for most of
  the build, and the screenshots were taken when it was not. The latest
  pictures were painted from egui's own tessellation rather than
  photographed from the screen, because the desktop was locked; they
  show the real layout and the real colours, but they are a rasteriser's
  idea of the frame, not the framebuffer itself.
* The Linux build has not been compiled or run. The dependency tree is
  resolved for `x86_64-unknown-linux-gnu` (390 package names) but no
  Linux binary was produced.
* **The file dialog has only been run on Windows.** The COM backend was
  opened and waited for, on this machine. The Linux portal backend and
  the macOS `NSOpenPanel` are the upstream code paths, but neither has
  been run here, and the macOS panel has no "All files" filter (the
  filters are merged into one flat list of allowed types there, where a
  `*` is a literal extension rather than a wildcard).
* **The dialog is not parented to the app's window.** `eframe` keeps
  the raw window handle private, so there is no handle to give `rfd`.
  The dialog is a window of its own; it comes to the front, because a
  process that owns the foreground may always bring its own windows
  forward, but it is not modal to the app's window.
* The SIP domain is not applied to the From/To URI — M6, as noted
  above.
