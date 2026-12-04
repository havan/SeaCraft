//! Programmatic control of the running app: a loopback JSON-lines socket for
//! agents and scripted tests.
//!
//! `--control HOST:PORT` binds the socket (see [`spawn_listener`]); every
//! accepted connection sends one request per JSON line and gets one
//! single-line JSON reply, `{"ok": true, "result": …}` or
//! `{"ok": false, "error": "…"}`. The app serves the queue once per frame
//! ([`crate::App::process_control`]), so a request reads and edits exactly the
//! state the next painted frame shows, and input methods (`ui.click`,
//! `ui.drag`, …) are injected into the next frame's [`egui::RawInput`].
//!
//! Adapted from Tangency Labs' `fieldcraft/crates/ui-egui/src/control.rs`
//! (MIT OR Apache-2.0): the request/reply shape, the synthetic-input queue and
//! the validate-then-apply style. Nothing is copied verbatim — the methods
//! below are SeaCraft's own. See `ATTRIBUTION.md`.
//!
//! Requests are untrusted input: every number is checked for finiteness and
//! range, every index against the model's size, and nothing here panics.

use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui;
use seacraft_core::math::Vec3;
use seacraft_core::{AnalysisMode, SubdivisionMode};
use serde_json::{json, Value};

use crate::commands;
use crate::render::{self, Scene};
use crate::App;

/// Longest accepted request line. A hostile client cannot make the reader
/// allocate more than this per line.
const MAX_LINE: usize = 64 * 1024;
/// How long a connection waits for the window to answer one request.
const REPLY_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a connection waits for a request a worker answers ([`reply_later`]).
const WORKER_TIMEOUT: Duration = Duration::from_secs(300);

/// How long a connection waits for the reply to `method`.
fn reply_timeout(method: &str) -> Duration {
    match method {
        "build.templates"
        | "build.panels"
        | "build.materials"
        | "stability.heel"
        | "heel_equilibrium"
        | "damage.floodable"
        | "model.import_offsets" => WORKER_TIMEOUT,
        _ => REPLY_TIMEOUT,
    }
}

/// Answers a request from a worker thread, so slow work never holds the window: `work` runs
/// there and its result goes to `reply` as [`handle`] would send it, with the model `revision`
/// it was computed on and whether the window's model has changed since (`watch`, from
/// [`App::revision_watch`]). A result that is not a JSON object is sent as it is. The worker's
/// writes are held to the request's write roots ([`seacraft_core::io::within_write_roots`]).
fn reply_later(
    reply: Sender<Value>,
    revision: u64,
    watch: Arc<AtomicU64>,
    work: impl FnOnce() -> Result<Value, String> + Send + 'static,
) {
    let write_roots = seacraft_core::io::write_roots();
    let spawned = std::thread::Builder::new()
        .name("seacraft-control-work".into())
        .spawn(move || {
            let res = seacraft_core::io::within_write_roots(&write_roots, || {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
            });
            let answer = match res {
                Ok(Ok(mut v)) => {
                    if let Some(o) = v.as_object_mut() {
                        o.insert("revision".into(), json!(revision));
                        let changed = watch.load(Ordering::SeqCst) != revision;
                        o.insert("model_changed".into(), json!(changed));
                    }
                    json!({ "ok": true, "result": v })
                }
                Ok(Err(e)) => error(e),
                Err(payload) => error(format!("internal error: {}", panic_message(&*payload))),
            };
            let _ = reply.send(answer);
        });
    if let Err(e) = spawned {
        // The sender went with the closure; the connection's wait ends in its timeout.
        eprintln!("seacraft-gui: cannot start a worker for a control request: {e}");
    }
}
/// Largest image side `ui.render` accepts, in pixels.
const MAX_RENDER: usize = 4096;
/// The default `ui.render` image size.
const RENDER_DEFAULT: [usize; 2] = [1280, 800];
/// Most synthetic events that may wait for a frame.
pub const MAX_SYNTHETIC: usize = 512;
/// Largest absolute angle or length a camera request may give, in metres.
const MAX_CAMERA: f64 = 1e6;
/// Largest absolute position a synthetic pointer event may give, in points.
const MAX_POINT: f64 = 1e6;
/// Pitch stops just short of the pole, where the camera basis degenerates.
const MAX_PITCH: f64 = std::f64::consts::FRAC_PI_2 - 0.001;

/// One request from the socket, handed to the app thread with the channel that
/// carries the reply back.
pub struct ControlRequest {
    pub method: String,
    pub params: Value,
    pub reply: Sender<Value>,
}

impl ControlRequest {
    /// A request whose reply goes to `reply`. The socket thread makes the
    /// channel and waits on it, so the window never blocks on a client.
    pub fn new(method: impl Into<String>, params: Value, reply: Sender<Value>) -> Self {
        Self {
            method: method.into(),
            params,
            reply,
        }
    }
}

/// Options for starting the loopback control socket.
#[derive(Clone, Debug, Default)]
pub struct ControlOptions {
    /// Explicit token file path (overrides default $XDG_RUNTIME_DIR/seacraft-control-<port>.token).
    pub token_file: Option<std::path::PathBuf>,
    /// Disable control channel authentication (warning printed).
    pub no_auth: bool,
    /// Explicit token string (used in testing).
    pub explicit_token: Option<String>,
}

/// The result of spawning a control listener.
pub struct ControlListener {
    pub addr: SocketAddr,
    pub token: Option<String>,
    pub token_file: Option<seacraft_core::control_auth::TokenFile>,
    pub receiver: Receiver<ControlRequest>,
}

/// Bind `addr` and serve JSON lines on a background thread.
///
/// Returns the listener information (bound address, token, token file RAII guard, and request receiver).
pub fn spawn_listener(addr: &str, opts: ControlOptions) -> std::io::Result<ControlListener> {
    let listener = TcpListener::bind(addr)?;
    let local = listener.local_addr()?;
    let (tx, rx) = mpsc::channel();

    let (token, token_file) = if opts.no_auth {
        eprintln!(
            "seacraft-gui: warning: control channel authentication is disabled (--control-no-auth)"
        );
        (None, None)
    } else {
        let token = match opts.explicit_token {
            Some(t) => t,
            None => seacraft_core::control_auth::generate_token()?,
        };
        let token_path = opts
            .token_file
            .unwrap_or_else(|| seacraft_core::control_auth::default_token_path(local.port()));
        seacraft_core::control_auth::write_token_file(&token_path, &token)?;
        eprintln!(
            "seacraft-gui: control token written to {}",
            token_path.display()
        );
        let token_file = Some(seacraft_core::control_auth::TokenFile(token_path));
        (Some(token), token_file)
    };

    let thread_token = token.clone();
    std::thread::Builder::new()
        .name("seacraft-control".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let tx = tx.clone();
                let thread_token = thread_token.clone();
                let spawned = std::thread::Builder::new()
                    .name("seacraft-control-conn".into())
                    .spawn(move || serve(stream, &tx, thread_token));
                if spawned.is_err() {
                    // Out of threads: refusing the connection is the only
                    // safe answer, and it must not take the listener down.
                    continue;
                }
            }
        })?;
    Ok(ControlListener {
        addr: local,
        token,
        token_file,
        receiver: rx,
    })
}

/// Read one line, at most `max` bytes, from `reader`.
///
/// `Ok(None)` at end of stream. A line that does not fit is reported as
/// [`Line::TooLong`] and the rest of it is discarded, so the next line still
/// parses — the reader never holds more than `max` bytes.
fn read_line(reader: &mut impl BufRead, max: usize) -> std::io::Result<Option<Line>> {
    let mut buf: Vec<u8> = Vec::new();
    let mut too_long = false;
    loop {
        let available = match reader.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if available.is_empty() {
            if buf.is_empty() && !too_long {
                return Ok(None);
            }
            break;
        }
        let (end, consume) = match available.iter().position(|&b| b == b'\n') {
            Some(i) => (i, i + 1),
            None => (available.len(), available.len()),
        };
        if !too_long {
            if buf.len() + end > max {
                too_long = true;
                buf = Vec::new();
            } else {
                buf.extend_from_slice(&available[..end]);
            }
        }
        reader.consume(consume);
        if consume > end {
            break; // the newline was there
        }
    }
    if too_long {
        return Ok(Some(Line::TooLong));
    }
    match String::from_utf8(buf) {
        Ok(text) => Ok(Some(Line::Text(text))),
        Err(_) => Ok(Some(Line::NotUtf8)),
    }
}

enum Line {
    Text(String),
    TooLong,
    NotUtf8,
}

fn error(message: impl std::fmt::Display) -> Value {
    json!({ "ok": false, "error": message.to_string() })
}

fn serve(stream: TcpStream, tx: &Sender<ControlRequest>, expected_token: Option<String>) {
    let _ = stream.set_nodelay(true);
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let mut writer = stream;
    let mut reader = BufReader::new(read_half);
    let mut authenticated = expected_token.is_none();
    loop {
        let line = match read_line(&mut reader, MAX_LINE) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(_) => break,
        };
        let text = match line {
            Line::TooLong => {
                let _ = write_reply(
                    &mut writer,
                    &error(format!("line longer than {} KiB", MAX_LINE / 1024)),
                );
                if !authenticated {
                    break;
                }
                continue;
            }
            Line::NotUtf8 => {
                let _ = write_reply(&mut writer, &error("a request line must be UTF-8"));
                if !authenticated {
                    break;
                }
                continue;
            }
            Line::Text(text) if text.trim().is_empty() => continue,
            Line::Text(text) => text,
        };
        let (method, params) = match parse_request(&text) {
            Ok(pair) => pair,
            Err(e) => {
                let _ = write_reply(&mut writer, &error(e));
                if !authenticated {
                    break;
                }
                continue;
            }
        };

        if !authenticated {
            if method == "auth" {
                let token_param = params.get("token").and_then(Value::as_str).unwrap_or("");
                let expected = expected_token.as_deref().unwrap_or("");
                if seacraft_core::control_auth::tokens_match(token_param, expected) {
                    authenticated = true;
                    if !write_reply(
                        &mut writer,
                        &json!({ "ok": true, "result": { "authenticated": true } }),
                    ) {
                        break;
                    }
                    continue;
                } else {
                    let _ = write_reply(&mut writer, &error("unauthorized: invalid token"));
                    break;
                }
            } else {
                let _ = write_reply(
                    &mut writer,
                    &error("unauthorized: first request must be auth"),
                );
                break;
            }
        }

        if method == "auth" {
            let token_param = params.get("token").and_then(Value::as_str).unwrap_or("");
            let expected = expected_token.as_deref().unwrap_or("");
            if expected_token.is_none()
                || seacraft_core::control_auth::tokens_match(token_param, expected)
            {
                if !write_reply(
                    &mut writer,
                    &json!({ "ok": true, "result": { "authenticated": true } }),
                ) {
                    break;
                }
            } else {
                let _ = write_reply(&mut writer, &error("unauthorized: invalid token"));
                break;
            }
            continue;
        }

        let (reply_tx, reply_rx) = mpsc::channel();
        let timeout = reply_timeout(&method);
        let named = method.clone();
        if tx
            .send(ControlRequest::new(method, params, reply_tx))
            .is_err()
        {
            break; // the window is gone
        }
        let reply = match reply_rx.recv_timeout(timeout) {
            Ok(v) => v,
            Err(mpsc::RecvTimeoutError::Timeout) => error(format!(
                "`{}`: the window did not answer within {} s",
                named,
                timeout.as_secs()
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if !write_reply(&mut writer, &reply) {
            break;
        }
    }
}

/// Parse one request line into `(method, params)`. The params default to `{}`.
fn parse_request(text: &str) -> Result<(String, Value), String> {
    let value: Value = serde_json::from_str(text).map_err(|e| format!("invalid JSON: {e}"))?;
    let method = value
        .get("method")
        .and_then(Value::as_str)
        .ok_or("a request needs a string `method`")?
        .to_string();
    let params = match value.get("params") {
        None | Some(Value::Null) => json!({}),
        Some(p) => p.clone(),
    };
    Ok((method, params))
}

/// Write one reply line. A value serde_json cannot render (it cannot happen for
/// the replies produced here) still gets an answer rather than silence.
fn write_reply(stream: &mut TcpStream, reply: &Value) -> bool {
    let text = serde_json::to_string(reply).unwrap_or_else(|_| {
        "{\"ok\":false,\"error\":\"the reply could not be encoded\"}".to_string()
    });
    stream.write_all(text.as_bytes()).is_ok()
        && stream.write_all(b"\n").is_ok()
        && stream.flush().is_ok()
}

// ---- parameter helpers -------------------------------------------------

/// A command result as the reply's JSON.
fn reply<T: serde::Serialize>(result: T) -> Result<Value, String> {
    serde_json::to_value(result).map_err(|e| e.to_string())
}

/// A command result as the reply's JSON, marked as computed by the app (the
/// headless MCP server answers the same methods with its own backend).
fn reply_app<T: serde::Serialize>(result: T) -> Result<Value, String> {
    let mut v = reply(result)?;
    if let Some(o) = v.as_object_mut() {
        o.insert("backend".into(), json!("app"));
    }
    Ok(v)
}

/// An optional subdivision `level` from 0 to 6, rounded; `None` means the
/// app's own level.
fn level_arg(p: &Value) -> Result<Option<u8>, String> {
    match p.get("level") {
        None | Some(Value::Null) => Ok(None),
        Some(_) => Ok(number_in(p, "level", 0.0..=6.0)?.map(|l| l.round() as u8)),
    }
}

/// A finite `f64` from `key`, or an error naming the type problem.
fn number(p: &Value, key: &str) -> Result<Option<f64>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_f64()
            .filter(|x| x.is_finite())
            .map(Some)
            .ok_or_else(|| format!("`{key}` must be a finite number")),
    }
}

/// An optional array of finite numbers from `key`.
fn numbers(p: &Value, key: &str) -> Result<Option<Vec<f64>>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            if items.len() > 10_000 {
                return Err(format!("`{key}` has too many entries (at most 10000)"));
            }
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item.as_f64().filter(|x| x.is_finite()) {
                    Some(n) => out.push(n),
                    None => return Err(format!("`{key}` must contain only finite numbers")),
                }
            }
            Ok(Some(out))
        }
        Some(_) => Err(format!("`{key}` must be an array of numbers")),
    }
}

/// A finite `f64` from `key` inside `range`.
fn number_in(
    p: &Value,
    key: &str,
    range: std::ops::RangeInclusive<f64>,
) -> Result<Option<f64>, String> {
    match number(p, key)? {
        None => Ok(None),
        Some(x) if range.contains(&x) => Ok(Some(x)),
        Some(_) => Err(format!(
            "`{key}` must be from {} to {}",
            range.start(),
            range.end()
        )),
    }
}

fn boolean(p: &Value, key: &str) -> Result<Option<bool>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(v)) => Ok(Some(*v)),
        Some(_) => Err(format!("`{key}` must be true or false")),
    }
}

fn text<'a>(p: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(format!("`{key}` must be a string")),
    }
}

/// A whole number in `0..max` (exclusive `max`).
fn index_at(p: &Value, key: &str, max: usize) -> Result<Option<usize>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let x = v
                .as_f64()
                .filter(|x| x.is_finite() && x.fract() == 0.0 && *x >= 0.0 && *x < max as f64)
                .ok_or_else(|| {
                    format!(
                        "`{key}` must be a whole number from 0 to {}",
                        max.saturating_sub(1)
                    )
                })?;
            Ok(Some(x as usize))
        }
    }
}

/// The layer a request is about: `layer` (an index) or `layer_id` (the
/// layer's `.fef` id), not both.
fn layer_arg(app: &App, p: &Value) -> Result<Option<usize>, String> {
    let index = index_at(p, "layer", app.layer_count())?;
    let by_id = match p.get("layer_id") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let id = v
                .as_f64()
                .filter(|x| x.is_finite() && x.fract() == 0.0)
                .ok_or("`layer_id` must be a whole number")?;
            let found = app
                .surface()
                .and_then(|s| s.layers.iter().position(|l| l.id as f64 == id))
                .ok_or_else(|| format!("no layer has id {id}"))?;
            Some(found)
        }
    };
    match (index, by_id) {
        (Some(_), Some(_)) => Err("give `layer` or `layer_id`, not both".into()),
        (a, b) => Ok(a.or(b)),
    }
}

/// A layer colour: `0xRRGGBB` as a number, or a `"#rrggbb"` string.
fn layer_colour_arg(p: &Value) -> Result<Option<i32>, String> {
    let bad = || "`color` must be 0xRRGGBB as a number, or \"#rrggbb\"".to_string();
    match p.get("color") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let hex = s.strip_prefix('#').ok_or_else(bad)?;
            if hex.len() != 6 {
                return Err(bad());
            }
            i32::from_str_radix(hex, 16).map(Some).map_err(|_| bad())
        }
        Some(v) => {
            let x = v
                .as_f64()
                .filter(|x| x.fract() == 0.0 && (0.0..=16_777_215.0).contains(x))
                .ok_or_else(bad)?;
            Ok(Some(x as i32))
        }
    }
}

fn u64_arg(p: &Value, key: &str) -> Result<Option<u64>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .or_else(|| {
                v.as_f64()
                    .filter(|x| x.is_finite() && x.fract() == 0.0 && *x >= 0.0)
                    .map(|x| x as u64)
            })
            .map(Some)
            .ok_or_else(|| format!("`{key}` must be an unsigned integer")),
    }
}

/// Exactly three finite numbers.
fn triple(v: &Value, key: &str) -> Result<Vec3, String> {
    let bad = || format!("`{key}` must be three finite numbers [x, y, z]");
    let list = v.as_array().filter(|a| a.len() == 3).ok_or_else(bad)?;
    let mut out = [0.0; 3];
    for (slot, value) in out.iter_mut().zip(list) {
        *slot = value.as_f64().filter(|x| x.is_finite()).ok_or_else(bad)?;
    }
    Ok(Vec3::new(out[0], out[1], out[2]))
}

/// Parse optional `"connected"` preset and `"reach_m"` override for point moves.
fn connected_arg(
    p: &Value,
) -> Result<Option<(seacraft_core::connected::ConnectedPreset, Option<f64>)>, String> {
    let preset = match p.get("connected") {
        None | Some(Value::Null) => None,
        Some(v) => Some(seacraft_core::connected::preset_from_json(v)?),
    };
    let reach_m = match p.get("reach_m") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_f64()
                .filter(|x| x.is_finite() && *x > 0.0)
                .ok_or("`reach_m` must be a finite number greater than 0")?,
        ),
    };
    if reach_m.is_some() && preset.is_none() {
        return Err("`reach_m` requires `connected`".into());
    }
    Ok(preset.map(|p| (p, reach_m)))
}

/// A pointer position in window points.
fn position(p: &Value) -> Result<egui::Pos2, String> {
    let bad = || "`x` and `y` must be finite window coordinates".to_string();
    let x = p
        .get("x")
        .and_then(Value::as_f64)
        .filter(|x| x.is_finite() && x.abs() <= MAX_POINT)
        .ok_or_else(bad)?;
    let y = p
        .get("y")
        .and_then(Value::as_f64)
        .filter(|x| x.is_finite() && x.abs() <= MAX_POINT)
        .ok_or_else(bad)?;
    Ok(egui::pos2(x as f32, y as f32))
}

/// `[x, y]` as a pointer position, for the drag endpoints.
fn point_pair(p: &Value, key: &str) -> Result<Option<egui::Pos2>, String> {
    let Some(v) = p.get(key) else { return Ok(None) };
    if v.is_null() {
        return Ok(None);
    }
    let bad = || format!("`{key}` must be [x, y] in window points");
    let list = v.as_array().filter(|a| a.len() == 2).ok_or_else(bad)?;
    let mut out = [0.0f32; 2];
    for (slot, value) in out.iter_mut().zip(list) {
        *slot = value
            .as_f64()
            .filter(|x| x.is_finite() && x.abs() <= MAX_POINT)
            .ok_or_else(bad)? as f32;
    }
    Ok(Some(egui::pos2(out[0], out[1])))
}

fn modifiers(p: &Value) -> egui::Modifiers {
    let on = |key: &str| p.get(key).and_then(Value::as_bool).unwrap_or(false);
    egui::Modifiers {
        shift: on("shift"),
        ctrl: on("ctrl"),
        command: on("ctrl") || on("cmd") || on("command"),
        alt: on("alt"),
        ..Default::default()
    }
}

fn pointer_button(name: Option<&str>) -> Result<egui::PointerButton, String> {
    match name {
        None | Some("left") | Some("primary") => Ok(egui::PointerButton::Primary),
        Some("right") | Some("secondary") => Ok(egui::PointerButton::Secondary),
        Some("middle") => Ok(egui::PointerButton::Middle),
        Some(other) => Err(format!(
            "`button` must be left, right or middle, not `{other}`"
        )),
    }
}

fn key_from(name: &str) -> Option<egui::Key> {
    let lower = name.to_ascii_lowercase();
    let alias = match lower.as_str() {
        "enter" | "return" => Some(egui::Key::Enter),
        "esc" | "escape" => Some(egui::Key::Escape),
        "delete" | "del" => Some(egui::Key::Delete),
        "space" => Some(egui::Key::Space),
        "tab" => Some(egui::Key::Tab),
        _ => None,
    };
    alias.or_else(|| egui::Key::from_name(name)).or_else(|| {
        // `num1`…`num4` name the number keys the viewport shortcuts use.
        let digit = lower.strip_prefix("num")?.chars().next()?;
        egui::Key::from_name(&digit.to_string())
    })
}

fn analysis_from(name: &str) -> Option<AnalysisMode> {
    Some(match name {
        "shaded" => AnalysisMode::Shaded,
        "zebra" => AnalysisMode::Zebra { stripes: 14.0 },
        "curvature" => AnalysisMode::Curvature { radius: 1.0 },
        "draft" => AnalysisMode::Draft { angle_deg: 3.0 },
        _ => return None,
    })
}

fn button_event(
    pos: egui::Pos2,
    button: egui::PointerButton,
    pressed: bool,
    modifiers: egui::Modifiers,
) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers,
    }
}

fn key_event(key: egui::Key, pressed: bool, modifiers: egui::Modifiers) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers,
    }
}

fn mode_name(mode: SubdivisionMode) -> &'static str {
    match mode {
        SubdivisionMode::Loop => "loop",
        SubdivisionMode::CatmullClark => "catmull-clark",
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

// ---- the methods -------------------------------------------------------

/// Answer one request. Every arm validates its input before touching the app,
/// so a bad request leaves the window exactly as it was.
/// Answers one request. `None` means a worker answers it later, on `req.reply`
/// ([`reply_later`]); the caller sends `Some` replies itself. While it runs, a file written under
/// a write root is written in folders opened from that root, so a folder swapped for a link after
/// [`App::check_control_write_path`] cannot lead the write out of it
/// ([`seacraft_core::io::within_write_roots`]).
pub fn handle(app: &mut App, ctx: &egui::Context, req: &ControlRequest) -> Option<Value> {
    let empty = Value::Object(serde_json::Map::new());
    let p = if req.params.is_null() {
        &empty
    } else {
        &req.params
    };
    if !p.is_object() {
        return Some(error("`params` must be a JSON object"));
    }
    let write_roots = app.control_roots().write_roots.clone();
    let res = seacraft_core::io::within_write_roots(&write_roots, || {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match req.method.as_str() {
            "build.templates" => build_templates(app, p, &req.reply),
            "build.panels" => build_panels(app, p, &req.reply),
            "build.materials" => build_materials(app, p, &req.reply),
            "damage.floodable" => damage_floodable(app, p, &req.reply),
            "model.import_offsets" => import_offsets(app, p, &req.reply),
            "stability.heel" | "heel_equilibrium" => stability_heel(app, p, &req.reply),
            _ => handle_inner(app, ctx, req, p).map(Some),
        }))
    });
    // A `build.materials` worker still running sees a schedule this request changed.
    app.sync_schedule_watch();
    match res {
        Ok(Ok(Some(v))) => Some(json!({ "ok": true, "result": v })),
        Ok(Ok(None)) => None,
        Ok(Err(e)) => Some(error(e)),
        Err(payload) => {
            let msg = panic_message(&*payload);
            Some(error(format!("internal error: {msg}")))
        }
    }
}

/// An optional array of strings from `key`; `what` names one entry in the error.
fn strings(p: &Value, key: &str, what: &str) -> Result<Option<Vec<String>>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) if items.len() <= 10_000 => items
            .iter()
            .map(|v| v.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .map(Some)
            .ok_or_else(|| format!("`{key}` must be an array of {what}s")),
        Some(_) => Err(format!("`{key}` must be an array of {what}s")),
    }
}

/// An optional locale tag (`"en"` or `"tr"`).
fn opt_locale(p: &Value) -> Result<Option<seacraft_core::i18n::Locale>, String> {
    match p.get("locale") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => seacraft_core::i18n::Locale::from_code(s)
            .map(Some)
            .ok_or_else(|| format!("`locale` must be one of \"en\", \"tr\" (got `{s}`)")),
        Some(_) => Err("`locale` must be a string (\"en\" or \"tr\")".to_string()),
    }
}

/// The `build.panels` (and MCP `export_panels`) arguments as panels parameters, every choice
/// checked but the page, which [`build_panels`] checks after the PDF-only refusal: a refusal
/// names the argument.
fn panels_params(p: &Value) -> Result<commands::PanelsParams, String> {
    use seacraft_core::templates::{StationChoice, MAX_STATIONS};
    let given: Vec<&str> = ["stations", "spacing", "at"]
        .into_iter()
        .filter(|k| !matches!(p.get(*k), None | Some(Value::Null)))
        .collect();
    if given.len() > 1 {
        return Err(format!(
            "give one of `stations`, `spacing` and `at`, not `{}`",
            given.join("` and `")
        ));
    }
    let d = commands::PanelsParams::default();
    let stations = if let Some(n) = number_in(p, "stations", 2.0..=MAX_STATIONS as f64)? {
        if n.fract() != 0.0 {
            return Err("`stations` must be a whole number".into());
        }
        StationChoice::Count(n as usize)
    } else if let Some(s) = number_in(p, "spacing", 0.001..=1.0e4)? {
        StationChoice::Spacing(s)
    } else if let Some(xs) = numbers(p, "at")? {
        StationChoice::At(xs)
    } else {
        d.stations.clone()
    };
    let choices = seacraft_core::panel_choices::Choices {
        max_seam_drift_mm: number(p, "max_seam_drift_mm")?.unwrap_or(d.choices.max_seam_drift_mm),
        max_stretch_pct: number(p, "max_stretch_pct")?.unwrap_or(d.choices.max_stretch_pct),
        offset_spacing_mm: number(p, "offset_spacing_mm")?.unwrap_or(d.choices.offset_spacing_mm),
        stock_mm: text(p, "stock_mm")?.map_or(d.choices.stock_mm.clone(), str::to_owned),
        scarf_mm: number(p, "scarf_mm")?.unwrap_or(d.choices.scarf_mm),
        nest: text(p, "nest")?.map_or(d.choices.nest.clone(), str::to_owned),
        gap_mm: number(p, "gap_mm")?.unwrap_or(d.choices.gap_mm),
    };
    seacraft_core::panel_choices::check(&choices).map_err(|e| e.to_string())?;
    let scale = match text(p, "scale")? {
        Some(scale) => {
            seacraft_core::units::parse_scale(scale).map_err(|e| format!("`scale`: {e}"))?
        }
        None => d.scale,
    };
    let params = commands::PanelsParams {
        level: level_arg(p)?,
        layers: strings(p, "layers", "layer name")?,
        stations,
        choices,
        imperial: boolean(p, "imperial")?.unwrap_or(d.imperial),
        allow_undevelopable: boolean(p, "allow_undevelopable")?.unwrap_or(d.allow_undevelopable),
        offsets_pages: boolean(p, "offsets_pages")?.unwrap_or(d.offsets_pages),
        paper: text(p, "paper")?.map_or(d.paper.clone(), str::to_owned),
        single_page: boolean(p, "single_page")?.unwrap_or(d.single_page),
        margin_mm: number_in(p, "margin_mm", 0.0..=100.0)?.unwrap_or(d.margin_mm),
        overlap_mm: number_in(p, "overlap_mm", 0.0..=100.0)?.unwrap_or(d.overlap_mm),
        scale,
    };
    Ok(params)
}

/// `build.panels`: checked here; measured, and written when `path` is given, by a worker
/// ([`reply_later`]). Without `path`, the window's own measurement answers at once when it is
/// current for the same options.
fn build_panels(app: &mut App, p: &Value, reply: &Sender<Value>) -> Result<Option<Value>, String> {
    let params = panels_params(p)?;
    let locale = opt_locale(p)?.unwrap_or(seacraft_core::i18n::Locale::En);
    let target = match text(p, "path")?.filter(|s| !s.trim().is_empty()) {
        None => None,
        Some(path) => {
            let path = std::path::PathBuf::from(path.trim());
            let extension = path
                .extension()
                .map(|e| e.to_string_lossy().into_owned())
                .unwrap_or_default();
            let given: Vec<&str> = ["paper", "single_page", "margin_mm", "overlap_mm"]
                .into_iter()
                .filter(|k| !matches!(p.get(*k), None | Some(Value::Null)))
                .collect();
            seacraft_core::panel_choices::pdf_only(&extension, &given)?;
            let validated = app.check_control_write_path(&path)?;
            let format = params.format_for(&validated)?;
            Some((validated, format))
        }
    };
    // After the PDF-only refusal: a page that does not work is no reason to refuse an SVG.
    params.setup()?;
    if target.is_none() {
        let same = params.measured() == app.panels_params().measured() && locale == app.locale();
        if let Some(pv) = app.panels_preview().filter(|_| same) {
            let mut v = pv.set.summary();
            v["revision"] = json!(pv.revision);
            v["model_changed"] = json!(false);
            return Ok(Some(v));
        }
    }
    let surface = app
        .surface()
        .ok_or("build.panels: no model is loaded")?
        .clone();
    let (level, mode, revision) = (
        app.subdivision_level(),
        app.subdivision_mode(),
        app.revision(),
    );
    let write_roots = app.control_roots().write_roots.clone();
    reply_later(reply.clone(), revision, app.revision_watch(), move || {
        let pv = commands::panels_in_locale(&surface, level, mode, &params, revision, locale)?;
        let mut v = pv.set.summary();
        let Some((path, format)) = target else {
            return Ok(v);
        };
        // The reply is English; `locale` only sets the document's language.
        if let Some(reason) = commands::panels_refusal(&pv.set, &params) {
            v["written"] = json!(false);
            v["reason"] = json!(reason);
            return Ok(v);
        }
        let file = commands::panels_file_locale(&pv.set, &params, format, locale)?;
        let mut sheet_paths = Vec::with_capacity(file.per_sheet.len());
        for i in 0..file.per_sheet.len() {
            let p = seacraft_core::panels::sheet_file_name(&path, i);
            let checked = seacraft_core::control_auth::check_write_path(&p, &write_roots)?;
            sheet_paths.push(checked);
        }
        let mut writes: Vec<(&std::path::Path, &[u8])> =
            vec![(path.as_path(), file.bytes.as_slice())];
        for (p, bytes) in sheet_paths.iter().zip(&file.per_sheet) {
            writes.push((p.as_path(), bytes.as_slice()));
        }
        let all_paths: Vec<&std::path::Path> = writes.iter().map(|(p, _)| *p).collect();
        let shared = if all_paths.len() > 1 {
            seacraft_core::io::shared_output(&all_paths)
        } else {
            Ok(None)
        };
        if let Some((i, j)) = shared.map_err(|e| format!("cannot write {}: {e}", path.display()))? {
            return Err(format!(
                "`{}` and `{}` resolve to the same file: each output needs a file of its own",
                all_paths[i].display(),
                all_paths[j].display()
            ));
        }
        seacraft_core::io::write_all_atomic(&writes)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        let stale = seacraft_core::panels::stale_sheet_files(&path, sheet_paths.len());
        let missing: Vec<String> = file.missing.iter().map(char::to_string).collect();
        let sheet_files: Vec<String> = sheet_paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        v["written"] = json!(true);
        v["path"] = json!(path.to_string_lossy());
        v["format"] = json!(format.name());
        v["bytes"] = json!(file.bytes.len());
        v["pages"] = json!(file.pages);
        v["layout_pages"] = json!(file.layout_pages);
        v["offsets_pages"] = json!(file.offsets_pages);
        v["sheet_files"] = json!(sheet_files);
        v["stale_sheet_files"] = json!(stale
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect::<Vec<_>>());
        v["warnings"] = json!(seacraft_core::panels::stale_sheet_note(&stale)
            .into_iter()
            .collect::<Vec<_>>());
        v["missing_characters"] = json!(missing);
        Ok(v)
    });
    Ok(None)
}

/// `build.materials`: the project's schedule checked here, the estimate measured by a worker
/// ([`reply_later`]) on the refined mesh at `level` and `mode` (default: the app's). Read-only:
/// `loading.put_item` adds the total to a condition, with the reply's `revision`.
fn build_materials(
    app: &mut App,
    p: &Value,
    reply: &Sender<Value>,
) -> Result<Option<Value>, String> {
    let err = |e: String| format!("build.materials: {e}");
    let level = level_arg(p)?.unwrap_or_else(|| app.subdivision_level());
    let mode = match text(p, "mode")? {
        None => app.subdivision_mode(),
        Some("loop") => SubdivisionMode::Loop,
        Some("cc" | "catmull-clark") => SubdivisionMode::CatmullClark,
        Some(other) => {
            return Err(err(format!(
                "`mode` must be \"loop\" or \"cc\", not `{other}`"
            )))
        }
    };
    let given = app.project().materials.clone();
    if let Some(e) = app.materials_unknown() {
        return Err(err(unread_schedule(e)));
    }
    let schedule = given.clone().unwrap_or_default();
    schedule
        .validate()
        .map_err(|e| err(format!("the schedule is invalid: {e}")))?;
    let surface = app
        .surface()
        .ok_or_else(|| err("no model is loaded".into()))?
        .clone();
    let schedule_watch = app.schedule_watch();
    let seen = schedule_watch.load(Ordering::SeqCst);
    reply_later(
        reply.clone(),
        app.revision(),
        app.revision_watch(),
        move || {
            let sub = seacraft_core::subdiv::SubdivisionOptions { level, mode };
            let est = seacraft_core::materials::estimate(&surface, &schedule, sub);
            let mut v = serde_json::to_value(&est).map_err(|e| e.to_string())?;
            if let Some(o) = v.as_object_mut() {
                o.insert("level".into(), json!(level));
                o.insert("mode".into(), json!(mode_name(mode)));
                // What `loading.put_item` compares with the project's schedule then.
                o.insert(
                    "schedule".into(),
                    serde_json::to_value(&given).map_err(|e| e.to_string())?,
                );
                o.insert(
                    "note".into(),
                    json!(seacraft_core::not_validated_note(
                        seacraft_core::i18n::Locale::En
                    )),
                );
                o.insert("backend".into(), json!("app"));
            }
            mark_schedule_change(&mut v, seen, &schedule_watch);
            Ok(v)
        },
    );
    Ok(None)
}

/// `damage.floodable`: the floodable length curves and the compartments judged on them, from the project's
/// saved layout (`use_layout`, default true) with each given field replacing its saved one. Loading:
/// `displacement_t` (+ `lcg`), else `condition`, else the layout's condition, else the design draft.
/// Checked here, computed by a worker ([`reply_later`]); the overrides are never written to the project.
fn damage_floodable(
    app: &mut App,
    p: &Value,
    reply: &Sender<Value>,
) -> Result<Option<Value>, String> {
    use seacraft_core::floodable;
    let err = |e: String| format!("damage.floodable: {e}");
    let use_layout = boolean(p, "use_layout")?.unwrap_or(true);
    let condition = text(p, "condition")?.map(str::to_owned);
    let displacement = number_in(p, "displacement_t", 1e-6..=1e9)?;
    let lcg = number(p, "lcg")?;
    if displacement.is_some() && condition.is_some() {
        return Err(err(
            "give either `displacement_t` or `condition`, not both".into()
        ));
    }
    if lcg.is_some() && displacement.is_none() {
        return Err(err("`lcg` goes with `displacement_t`".into()));
    }
    let permeabilities = numbers(p, "permeabilities")?;
    let margin = number(p, "margin_m")?;
    let factor = number(p, "factor")?;
    let bulkheads = numbers(p, "bulkheads")?;
    let level = level_arg(p)?.unwrap_or_else(|| app.subdivision_level());
    let locale = opt_locale(p)?.unwrap_or(seacraft_core::i18n::Locale::En);
    let svg_path = match text(p, "svg_path")?.filter(|s| !s.trim().is_empty()) {
        Some(path) => Some(app.check_control_write_path(std::path::Path::new(path.trim()))?),
        None => None,
    };

    let saved = if use_layout {
        app.project().floodable.clone()
    } else {
        None
    };
    let from_layout = saved.is_some();
    let mut settings = saved.unwrap_or_default();
    if let Some(v) = permeabilities {
        settings.options.permeabilities = v;
    }
    if let Some(v) = margin {
        settings.options.margin_m = v;
    }
    if factor.is_some() {
        settings.options.factor = factor;
    }
    let strict = bulkheads.is_some() || !from_layout;
    if let Some(v) = bulkheads {
        settings.options.bulkheads = v;
    }
    floodable::validate_layout(&settings.options).map_err(err)?;
    // The loading is resolved after the overrides, so one given here stands in for a saved condition that
    // is gone.
    let case = if let Some(d) = displacement {
        seacraft_core::damage::DamageCase {
            displacement_t: Some(d),
            // `kg` does not enter the floodable length; set, it selects the explicit loading.
            kg: Some(0.0),
            lcg,
            ..Default::default()
        }
    } else {
        app.project()
            .floodable_case(condition.as_deref().or(settings.condition.as_deref()))
            .map_err(err)?
    };
    let surface = app
        .surface()
        .ok_or_else(|| err("no model is loaded".into()))?
        .clone();
    let hopts = app.floodable_hydro_options(level);
    reply_later(
        reply.clone(),
        app.revision(),
        app.revision_watch(),
        move || {
            // Saved bulkheads are judged leniently (one outside the hull is named, not refused); bulkheads
            // given here must lie inside the hull.
            let res = if strict {
                floodable::evaluate(&surface, &hopts, &case, &settings.options)
            } else {
                floodable::evaluate_layout(&surface, &hopts, &case, &settings.options)
            }
            .map_err(err)?;
            let written = match &svg_path {
                Some(path) => {
                    let tr = seacraft_core::i18n::Tr::new(locale);
                    let title = tr.fmt(
                        seacraft_core::i18n::Key::FloodableSvgTitle,
                        &[("name", &surface.settings.name)],
                    );
                    seacraft_core::io::write_atomic(path, floodable::svg_tr(&res, &title, tr))
                        .map_err(|e| err(format!("cannot write {}: {e}", path.display())))?;
                    json!(path.to_string_lossy())
                }
                None => Value::Null,
            };
            let mut v = serde_json::to_value(&res).map_err(|e| e.to_string())?;
            if let Some(o) = v.as_object_mut() {
                o.insert("level".into(), json!(level));
                o.insert(
                    "layout".into(),
                    json!(if from_layout { "project" } else { "none" }),
                );
                o.insert("backend".into(), json!("app"));
                o.insert("written".into(), written);
            }
            Ok(v)
        },
    );
    Ok(None)
}

/// Says in `v`, as `schedule_changed`, whether the schedule `watch` counts has changed since it
/// stood at `seen`, as [`reply_later`] says `model_changed` for the model.
fn mark_schedule_change(v: &mut Value, seen: u64, watch: &AtomicU64) {
    if let Some(o) = v.as_object_mut() {
        let changed = watch.load(Ordering::SeqCst) != seen;
        o.insert("schedule_changed".into(), json!(changed));
    }
}

/// Whether two schedules are the same, numbers equal to 1e-12 relative: a schedule echoed back
/// through JSON may come back a rounding step away, since `serde_json` does not parse every
/// float to the nearest one.
fn same_schedule(
    a: &Option<seacraft_core::materials::Materials>,
    b: &Option<seacraft_core::materials::Materials>,
) -> bool {
    fn close(a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Number(x), Value::Number(y)) => match (x.as_f64(), y.as_f64()) {
                (Some(x), Some(y)) => (x - y).abs() <= 1e-12 * x.abs().max(y.abs()),
                _ => x == y,
            },
            (Value::Array(x), Value::Array(y)) => {
                x.len() == y.len() && x.iter().zip(y).all(|(x, y)| close(x, y))
            }
            (Value::Object(x), Value::Object(y)) => {
                x.len() == y.len() && x.iter().all(|(k, x)| y.get(k).is_some_and(|y| close(x, y)))
            }
            _ => a == b,
        }
    }
    match (serde_json::to_value(a), serde_json::to_value(b)) {
        (Ok(a), Ok(b)) => close(&a, &b),
        _ => false,
    }
}

/// `loading.put_item`: one weight item into a loading condition of the project, as one undoable
/// edit. `revision` and, when given, `schedule` are the ones the item was measured with
/// (`build.materials` replies with both); a model or schedule changed since is refused, so a
/// stale estimate never goes in as current.
/// Why there is no estimate while the project file is unreadable and no schedule has been entered
/// since: its own schedule is unknown, not empty.
fn unread_schedule(error: &str) -> String {
    format!(
        "the project file could not be read ({error}), so its materials schedule is unknown; \
         enter one or fix the file first"
    )
}

fn put_loading_item(app: &mut App, p: &Value) -> Result<Value, String> {
    let condition = text(p, "condition")?
        .filter(|s| !s.trim().is_empty())
        .ok_or("missing `condition`: the name of a loading condition of the project")?;
    let item: seacraft_core::loading::WeightItem = match p.get("item") {
        None | Some(Value::Null) => return Err("missing `item` {name, mass_t, x, y, z}".into()),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("`item` must be {{name, mass_t, x, y, z}}: {e}"))?,
    };
    if item.name.trim().is_empty() {
        return Err("`item.name` must not be empty".into());
    }
    if !(item.mass_t.is_finite() && (0.0..=1.0e6).contains(&item.mass_t)) {
        return Err("`item.mass_t` must be from 0 to 1000000 t".into());
    }
    if [item.x, item.y, item.z]
        .iter()
        .any(|c| !(c.is_finite() && c.abs() <= 1.0e6))
    {
        return Err("`item` x, y and z must be finite numbers within 1000 km".into());
    }
    let revision = p
        .get("revision")
        .and_then(Value::as_u64)
        .ok_or("`revision` must be the whole number `build.materials` replied with")?;
    let also_replace_defaults = boolean(p, "also_replace_defaults")?.unwrap_or(false);
    // Given (`null` for none), the schedule the estimate was measured with.
    let schedule: Option<Option<seacraft_core::materials::Materials>> = match p.get("schedule") {
        None => None,
        Some(v) => Some(serde_json::from_value(v.clone()).map_err(|e| {
            format!("`schedule` must be the one `build.materials` replied with: {e}")
        })?),
    };
    let now = app.revision();
    if revision != now {
        return Err(format!(
            "the model changed since the estimate (revision {revision} → {now})"
        ));
    }
    if let Some(schedule) = &schedule {
        if !same_schedule(schedule, &app.project().materials) {
            return Err("the materials schedule changed since the estimate".into());
        }
        // An estimate with no schedule, while the project's could not be read, left it out.
        if schedule.is_none() {
            if let Some(e) = app.materials_unknown() {
                return Err(unread_schedule(e));
            }
        }
    }
    let also = if also_replace_defaults {
        seacraft_core::materials::replaced_names(&item.name)
    } else {
        Vec::new()
    };
    app.put_loading_item(
        condition,
        item.clone(),
        &also,
        seacraft_core::i18n::Locale::En,
    )?;
    Ok(json!({
        "condition": condition,
        "item": item,
        "revision": now,
        "dirty": app.is_dirty(),
        "undo_len": app.undo_len(),
    }))
}

/// `model.import_offsets`: the table read and checked here, fitted by the window's import job off
/// the window thread, installed by the frame that collects it, which then replies on `reply`; a
/// fit overtaken by another model replaces nothing and says so.
fn import_offsets(
    app: &mut App,
    p: &Value,
    reply: &Sender<Value>,
) -> Result<Option<Value>, String> {
    let path = text(p, "path")?.filter(|s| !s.trim().is_empty());
    let csv = match (text(p, "csv")?, path) {
        (Some(csv), _) if !csv.trim().is_empty() => csv.to_string(),
        (_, Some(path)) => {
            let validated = app.check_control_read_path(std::path::Path::new(path.trim()))?;
            std::fs::read_to_string(&validated)
                .map_err(|e| format!("{}: {e}", validated.display()))?
        }
        _ => return Err("give `csv` (the table's text) or `path`".into()),
    };
    let table = seacraft_core::offsets_import::parse(&csv)?;
    let mut opts = seacraft_core::offsets_fit::FitOptions::default();
    if let Some(rows) = index_at(p, "rows", seacraft_core::offsets_fit::MAX_ROWS + 1)? {
        opts.rows = rows;
    }
    opts.subdivision.level = level_arg(p)?.unwrap_or_else(|| app.subdivision_level());
    opts.subdivision.mode = match text(p, "mode")? {
        None => app.subdivision_mode(),
        Some("loop") => SubdivisionMode::Loop,
        Some("cc" | "catmull-clark") => SubdivisionMode::CatmullClark,
        Some(other) => return Err(format!("`mode` must be \"loop\" or \"cc\", not `{other}`")),
    };
    let draft = number(p, "draft")?;
    if draft.is_some_and(|d| d <= 0.0) {
        return Err("`draft` must be a positive length in metres".into());
    }
    // Leave out what the fit refuses, as the window's dialog does by default.
    let (table, left_out) = match p.get("leave_out_problems") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => (table, Vec::new()),
        Some(Value::Bool(true)) => seacraft_core::offsets_fit::resolve(&table, &opts)?,
        Some(_) => return Err("`leave_out_problems` must be true or false".into()),
    };
    let (source, name) = match path {
        Some(path) => (
            path.trim().to_string(),
            std::path::Path::new(path.trim())
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned()),
        ),
        None => ("model.import_offsets".to_string(), None),
    };
    app.start_import_job(
        table,
        opts,
        source,
        name,
        draft,
        left_out,
        Some(reply.clone()),
    )?;
    Ok(None)
}

/// `build.templates`: checked here, drawn and written by a worker ([`reply_later`]).
fn build_templates(
    app: &mut App,
    p: &Value,
    reply: &Sender<Value>,
) -> Result<Option<Value>, String> {
    use seacraft_core::templates::{StationChoice, Transom, MAX_SKIN_M, MAX_STATIONS};
    let locale = opt_locale(p)?.unwrap_or(seacraft_core::i18n::Locale::En);
    let path = text(p, "path")?
        .filter(|s| !s.trim().is_empty())
        .ok_or("missing `path`")?;
    let given: Vec<&str> = ["stations", "spacing", "at"]
        .into_iter()
        .filter(|k| !matches!(p.get(*k), None | Some(Value::Null)))
        .collect();
    if given.len() > 1 {
        return Err(format!(
            "give one of `stations`, `spacing` and `at`, not `{}`",
            given.join("` and `")
        ));
    }
    let defaults = commands::TemplatesParams::default();
    let stations = if let Some(n) = number_in(p, "stations", 2.0..=MAX_STATIONS as f64)? {
        StationChoice::Count(n.round() as usize)
    } else if let Some(s) = number_in(p, "spacing", 0.001..=1.0e4)? {
        StationChoice::Spacing(s)
    } else if let Some(xs) = numbers(p, "at")? {
        StationChoice::At(xs)
    } else {
        defaults.stations.clone()
    };
    let transom = match (number(p, "transom_x")?, number(p, "transom_rake_deg")?) {
        (Some(x), Some(rake_deg)) => Some(Transom { x, rake_deg }),
        (None, None) => None,
        _ => {
            return Err(
                "`transom_x` and `transom_rake_deg` go together: give both or neither".into(),
            )
        }
    };
    let paper = match text(p, "paper")? {
        Some(paper) => {
            seacraft_core::sheet::Paper::parse(paper).map_err(|e| format!("`paper`: {e}"))?;
            paper.to_owned()
        }
        None => defaults.paper.clone(),
    };
    let scale = match text(p, "scale")? {
        Some(scale) => {
            seacraft_core::units::parse_scale(scale).map_err(|e| format!("`scale`: {e}"))?
        }
        None => defaults.scale,
    };
    let params = commands::TemplatesParams {
        level: level_arg(p)?,
        stations,
        skin_mm: number_in(p, "skin_mm", 0.0..=MAX_SKIN_M * 1000.0)?.unwrap_or(defaults.skin_mm),
        half: boolean(p, "half")?.unwrap_or(defaults.half),
        strongback_z: number(p, "strongback_z")?,
        waterlines: numbers(p, "waterlines")?,
        profile: boolean(p, "profile")?.unwrap_or(defaults.profile),
        transom,
        paper,
        single_page: boolean(p, "single_page")?.unwrap_or(defaults.single_page),
        margin_mm: number_in(p, "margin_mm", 0.0..=100.0)?.unwrap_or(defaults.margin_mm),
        overlap_mm: number_in(p, "overlap_mm", 0.0..=100.0)?.unwrap_or(defaults.overlap_mm),
        scale,
        imperial: boolean(p, "imperial")?.unwrap_or(defaults.imperial),
    };
    let path = std::path::PathBuf::from(path.trim());
    let validated = app.check_control_write_path(&path)?;
    let format = params.format_for(&validated)?;
    let surface = app
        .surface()
        .ok_or("build.templates: no model is loaded")?
        .clone();
    let (level, mode) = (app.subdivision_level(), app.subdivision_mode());
    reply_later(
        reply.clone(),
        app.revision(),
        app.revision_watch(),
        move || {
            let r = commands::templates_in_locale(&surface, level, mode, &params, format, locale)?;
            seacraft_core::io::write_atomic(&validated, &r.bytes)
                .map_err(|e| format!("cannot write {}: {e}", validated.display()))?;
            let missing: Vec<String> = r.missing.iter().map(char::to_string).collect();
            Ok(json!({
                "path": validated.to_string_lossy(),
                "format": format.name(),
                "bytes": r.bytes.len(),
                "pages": r.pages,
                "sheets": r.rows,
                "warnings": r.warnings,
                "missing_characters": missing,
            }))
        },
    );
    Ok(None)
}

/// `stability.heel` / `heel_equilibrium`: inputs validated and snapshotted here,
/// solved on a worker ([`reply_later`]) so the window never blocks.
fn stability_heel(
    app: &mut App,
    p: &Value,
    reply: &Sender<Value>,
) -> Result<Option<Value>, String> {
    use seacraft_core::heel;
    enum Start {
        Condition(Box<seacraft_core::loading::LoadingCondition>),
        Bare {
            kg: f64,
            estimate: bool,
            lcg: Option<f64>,
        },
    }
    let err = |e: String| format!("stability.heel: {e}");
    let surface = app
        .surface()
        .ok_or_else(|| err("no model is loaded".into()))?
        .clone();
    let mut opts = app.hydro_options().clone();
    let level = match p.get("level") {
        None | Some(Value::Null) => app.subdivision_level(),
        Some(_) => number_in(p, "level", 0.0..=6.0)?
            .map(|l| l.round() as u8)
            .unwrap_or_else(|| app.subdivision_level()),
    };
    opts.subdivision = seacraft_core::subdiv::SubdivisionOptions {
        level,
        mode: app.subdivision_mode(),
    };
    let weights = match p.get("weights") {
        None | Some(Value::Null) => Vec::new(),
        Some(v) => heel::weights_from_json(v).map_err(err)?,
    };
    let at_heel = number_in(p, "heel", -90.0..=90.0)?;
    let start = if let Some(name) = text(p, "condition")? {
        let project = app.project();
        let c = project.loading_condition(Some(name)).map_err(err)?;
        let cond = project.with_windage(c);
        seacraft_core::loading::validate(&cond).map_err(err)?;
        Start::Condition(Box::new(cond))
    } else {
        let (kg, estimate) = match p.get("kg") {
            None | Some(Value::Null) => (
                app.kg()
                    .ok_or_else(|| err("set KG first (or pass `kg`)".into()))?,
                app.kg_is_estimate(),
            ),
            Some(_) => (
                number_in(p, "kg", 0.0..=1.0e3)?.ok_or_else(|| err("`kg` must be >= 0".into()))?,
                false,
            ),
        };
        if let Some(d) = number_in(p, "draft", 0.001..=1.0e3)? {
            opts.draft = d;
        }
        // The dock's LCG when it is free to trim, else the upright LCB.
        let lcg = number_in(p, "lcg", -1.0e4..=1.0e4)?
            .or_else(|| app.free_trim().then(|| app.lcg()).flatten());
        Start::Bare { kg, estimate, lcg }
    };
    reply_later(
        reply.clone(),
        app.revision(),
        app.revision_watch(),
        move || {
            let hull = seacraft_core::hydro::Hull::new(&surface, opts.subdivision);
            let mut warnings = Vec::new();
            let start = match start {
                Start::Condition(cond) => {
                    let res = seacraft_core::loading::evaluate(&surface, &opts, &cond);
                    if !res.equilibrium_found {
                        warnings.extend(res.warnings.iter().cloned());
                    }
                    heel::MassCondition::from_loading(&res, hull.keel)
                }
                Start::Bare { kg, estimate, lcg } => {
                    let mut m =
                        heel::MassCondition::bare(&hull, &opts, kg, lcg).ok_or_else(|| {
                            err(format!(
                                "the hull displaces nothing at draft {}",
                                opts.draft
                            ))
                        })?;
                    m.kg_estimate = estimate;
                    m
                }
            };
            let mut r = heel::report(&hull, &opts, &start, &weights, at_heel);
            warnings.extend(r.warnings);
            r.warnings = warnings;
            let mut v = serde_json::to_value(&r).map_err(|e| e.to_string())?;
            if let Some(o) = v.as_object_mut() {
                o.insert("backend".into(), json!("app"));
            }
            Ok(v)
        },
    );
    Ok(None)
}

fn handle_inner(
    app: &mut App,
    ctx: &egui::Context,
    req: &ControlRequest,
    p: &Value,
) -> Result<Value, String> {
    match req.method.as_str() {
        "ui.inspect" => Ok(inspect(app)),
        "ui.set" => {
            let object = p.as_object().ok_or("`params` must be a JSON object")?;
            // Read and validate everything first: a bad key must not leave a
            // half-applied state behind.
            let mut display = app.display().clone();
            let mut analysis: Option<AnalysisMode> = None;
            let mut level: Option<usize> = None;
            let mut active: Option<usize> = None;
            let mut loading_panel: Option<bool> = None;
            let mut damage_panel: Option<bool> = None;
            let mut windage_panel: Option<bool> = None;
            let mut performance_panel: Option<bool> = None;
            let mut analysis_dock: Option<bool> = None;
            let mut dock_tab: Option<crate::app::DesignDock> = None;
            let mut dock_wide: Option<bool> = None;
            let mut maximised: Option<bool> = None;
            let mut messages: Option<bool> = None;
            let mut templates: Option<bool> = None;
            let mut panels: Option<bool> = None;
            let mut waves: Option<bool> = None;
            let mut heel: Option<bool> = None;
            let mut floodable: Option<bool> = None;
            let mut connected_on: Option<bool> = None;
            let mut connected_preset: Option<String> = None;
            let mut connected_reach: Option<Option<f64>> = None;
            for (key, value) in object {
                match key.as_str() {
                    "shaded" => {
                        display.shaded = value.as_bool().ok_or("`shaded` must be true or false")?
                    }
                    "wireframe" => {
                        display.wireframe =
                            value.as_bool().ok_or("`wireframe` must be true or false")?
                    }
                    "control_net" => {
                        display.control_net = value
                            .as_bool()
                            .ok_or("`control_net` must be true or false")?
                    }
                    "points" => {
                        display.points = value.as_bool().ok_or("`points` must be true or false")?
                    }
                    "hidden_net" => {
                        let name = value.as_str().ok_or("`hidden_net` must be a string")?;
                        display.hidden_net =
                            crate::render::HiddenNet::from_key(name).ok_or_else(|| {
                                format!("`hidden_net` must be dimmed, hidden or same, not `{name}`")
                            })?;
                    }
                    "station_focus" => {
                        display.station_focus = value
                            .as_bool()
                            .ok_or("`station_focus` must be true or false")?
                    }
                    "waterplane" => {
                        display.waterplane = value
                            .as_bool()
                            .ok_or("`waterplane` must be true or false")?
                    }
                    "volumes" => {
                        display.volumes =
                            value.as_bool().ok_or("`volumes` must be true or false")?
                    }
                    "windage" => {
                        display.windage =
                            value.as_bool().ok_or("`windage` must be true or false")?
                    }
                    "grid" => {
                        display.grid = value.as_bool().ok_or("`grid` must be true or false")?
                    }
                    "orientation" => {
                        display.orientation = value
                            .as_bool()
                            .ok_or("`orientation` must be true or false")?
                    }
                    "combs" => {
                        display.combs = value.as_bool().ok_or("`combs` must be true or false")?
                    }
                    "curves" => {
                        display.curves = value.as_bool().ok_or("`curves` must be true or false")?
                    }
                    "stations" => {
                        display.stations =
                            whole_in(value, "stations", crate::render::STATIONS_RANGE)?
                    }
                    "buttocks" => {
                        display.buttocks =
                            whole_in(value, "buttocks", crate::render::BUTTOCKS_RANGE)?
                    }
                    "waterlines" => {
                        display.waterlines =
                            whole_in(value, "waterlines", crate::render::WATERLINES_RANGE)?
                    }
                    "comb_density" => {
                        display.comb_stride =
                            whole_in(value, "comb_density", crate::render::COMB_STRIDE_RANGE)?
                    }
                    "comb_scale" => {
                        let range = crate::render::COMB_SCALE_RANGE;
                        display.comb_scale = value
                            .as_f64()
                            .filter(|x| range.contains(x))
                            .ok_or_else(|| {
                                format!(
                                    "`comb_scale` must be a number from {} to {}",
                                    range.start(),
                                    range.end()
                                )
                            })?
                    }
                    "messages" => {
                        messages = Some(value.as_bool().ok_or("`messages` must be true or false")?)
                    }
                    "templates" => {
                        templates =
                            Some(value.as_bool().ok_or("`templates` must be true or false")?)
                    }
                    "panels" => {
                        panels = Some(value.as_bool().ok_or("`panels` must be true or false")?)
                    }
                    "waves" => {
                        waves = Some(value.as_bool().ok_or("`waves` must be true or false")?)
                    }
                    "heel" => heel = Some(value.as_bool().ok_or("`heel` must be true or false")?),
                    "floodable" => {
                        floodable =
                            Some(value.as_bool().ok_or("`floodable` must be true or false")?)
                    }
                    "analysis" => {
                        let name = value.as_str().ok_or("`analysis` must be a string")?;
                        analysis = Some(analysis_from(name).ok_or_else(|| {
                            format!("`analysis` must be shaded, zebra, curvature or draft, not `{name}`")
                        })?);
                    }
                    "level" => {
                        level = Some(
                            value
                                .as_f64()
                                .filter(|x| {
                                    x.is_finite() && x.fract() == 0.0 && (0.0..=5.0).contains(x)
                                })
                                .ok_or("`level` must be a whole number from 0 to 5")?
                                as usize,
                        );
                    }
                    "active_view" => {
                        active = Some(
                            value
                                .as_f64()
                                .filter(|x| {
                                    x.is_finite() && x.fract() == 0.0 && (0.0..=3.0).contains(x)
                                })
                                .ok_or("`active_view` must be a whole number from 0 to 3")?
                                as usize,
                        );
                    }
                    "loading_panel" => {
                        loading_panel = Some(
                            value
                                .as_bool()
                                .ok_or("`loading_panel` must be true or false")?,
                        )
                    }
                    "damage_panel" => {
                        damage_panel = Some(
                            value
                                .as_bool()
                                .ok_or("`damage_panel` must be true or false")?,
                        )
                    }
                    "windage_panel" => {
                        windage_panel = Some(
                            value
                                .as_bool()
                                .ok_or("`windage_panel` must be true or false")?,
                        )
                    }
                    "performance_panel" => {
                        performance_panel = Some(
                            value
                                .as_bool()
                                .ok_or("`performance_panel` must be true or false")?,
                        )
                    }
                    "analysis_dock" => {
                        analysis_dock = Some(
                            value
                                .as_bool()
                                .ok_or("`analysis_dock` must be true or false")?,
                        )
                    }
                    "dock_tab" => {
                        let name = value.as_str().ok_or("`dock_tab` must be a string")?;
                        dock_tab = Some(crate::app::DesignDock::from_key(name).ok_or_else(
                            || {
                                format!(
                                    "`dock_tab` must be hydro, loading, damage, windage or performance, not `{name}`"
                                )
                            },
                        )?);
                    }
                    "dock_wide" => {
                        dock_wide =
                            Some(value.as_bool().ok_or("`dock_wide` must be true or false")?)
                    }
                    "maximised" => {
                        maximised =
                            Some(value.as_bool().ok_or("`maximised` must be true or false")?)
                    }
                    "connected" => {
                        connected_on =
                            Some(value.as_bool().ok_or("`connected` must be true or false")?)
                    }
                    "connected_preset" => {
                        let name = value
                            .as_str()
                            .ok_or("`connected_preset` must be a string")?;
                        let presets = &app.preset_store().presets;
                        if !presets.iter().any(|p| p.name == name) {
                            let names: Vec<String> =
                                presets.iter().map(|p| format!("\"{}\"", p.name)).collect();
                            return Err(format!(
                                "unknown connected preset `{name}`; available: {}",
                                names.join(", ")
                            ));
                        }
                        connected_preset = Some(name.to_owned());
                    }
                    "connected_reach_m" => {
                        connected_reach = Some(if value.is_null() {
                            None
                        } else {
                            Some(
                                value
                                    .as_f64()
                                    .filter(|x| x.is_finite() && *x > 0.0)
                                    .ok_or("`connected_reach_m` must be a finite number greater than 0 or null")?,
                            )
                        });
                    }
                    other => return Err(format!("unknown setting `{other}`")),
                }
            }
            *app.display_mut() = display;
            if let Some(show) = messages {
                app.set_show_messages(show);
            }
            if let Some(show) = waves {
                app.set_wave_view_open(show);
            }
            if let Some(show) = heel {
                app.set_heel_view_open(show);
            }
            if let Some(show) = floodable {
                app.set_floodable_view_open(show);
            }
            if let Some(show) = templates {
                app.set_show_templates(show);
            }
            if let Some(show) = panels {
                if show {
                    app.open_builder_panels();
                } else {
                    app.set_show_panels(false);
                }
            }
            if let Some(show) = loading_panel {
                app.set_show_loading(show);
            }
            if let Some(show) = damage_panel {
                app.set_show_damage(show);
            }
            if let Some(show) = windage_panel {
                app.set_show_windage(show);
            }
            if let Some(show) = performance_panel {
                app.set_show_performance(show);
            }
            if let Some(tab) = dock_tab {
                app.set_dock_tab(tab);
            }
            if let Some(show) = analysis_dock {
                app.set_show_analysis(show);
            }
            if let Some(wide) = dock_wide {
                app.set_dock_wide(wide);
            }
            if let Some(mode) = analysis {
                app.set_analysis(mode);
            }
            if let Some(level) = level {
                app.set_subdivision_level(level as u8);
            }
            if let Some(view) = active {
                app.set_active_view(view);
            }
            // After `active_view`: maximising takes the (new) active view.
            if let Some(max) = maximised {
                app.set_maximised(max);
            }
            if let Some(on) = connected_on {
                app.set_connected_on(on);
            }
            if let Some(preset) = connected_preset {
                app.set_connected_preset(preset);
            }
            if let Some(reach) = connected_reach {
                app.set_connected_reach(reach);
            }
            Ok(inspect(app))
        }
        "ui.view" => {
            let what = text(p, "view")?.ok_or("missing `view`")?;
            match what {
                "fit" | "reset" => app.reset_cameras(),
                "perspective" => app.set_active_view(0),
                "profile" => app.set_active_view(1),
                "plan" => app.set_active_view(2),
                "body" => app.set_active_view(3),
                other => {
                    return Err(format!(
                        "unknown view `{other}` (fit, reset, perspective, profile, plan, body)"
                    ))
                }
            }
            Ok(json!({
                "active_view": app.active_view(),
                "camera": camera_json(app, app.active_view()),
            }))
        }
        "ui.camera" => {
            let view = index_at(p, "view", 4)?.unwrap_or_else(|| app.active_view());
            let yaw = number(p, "yaw")?;
            let pitch = number(p, "pitch")?;
            let distance = number_in(p, "distance", 0.0..=MAX_CAMERA)?;
            let ortho = number_in(p, "ortho_height", 0.0..=MAX_CAMERA)?;
            if distance == Some(0.0) || ortho == Some(0.0) {
                return Err("`distance` and `ortho_height` must be greater than 0".into());
            }
            let target = match p.get("target") {
                None | Some(Value::Null) => None,
                Some(v) => Some(triple(v, "target")?),
            };
            let camera = &mut app.cameras_mut()[view];
            if let Some(yaw) = yaw {
                camera.yaw = yaw.to_radians();
            }
            if let Some(pitch) = pitch {
                // A perspective eye exactly over the target degenerates the
                // basis, so stop just short of the pole.
                camera.pitch = pitch.to_radians().clamp(-MAX_PITCH, MAX_PITCH);
            }
            if let Some(distance) = distance {
                camera.distance = distance;
            }
            if let Some(ortho) = ortho {
                camera.ortho_height = ortho;
            }
            if let Some(target) = target {
                camera.target = target;
            }
            Ok(camera_json(app, view))
        }
        "ui.move" => {
            let pos = position(p)?;
            let queued = app.queue_events([egui::Event::PointerMoved(pos)])?;
            Ok(json!({ "queued": queued, "pending": app.synthetic_len() }))
        }
        "ui.click" => {
            let pos = position(p)?;
            let button = pointer_button(text(p, "button")?)?;
            let modifiers = modifiers(p);
            let clicks = if boolean(p, "double")?.unwrap_or(false) {
                2
            } else {
                1
            };
            let mut events = vec![egui::Event::PointerMoved(pos)];
            for _ in 0..clicks {
                events.push(button_event(pos, button, true, modifiers));
                events.push(button_event(pos, button, false, modifiers));
            }
            let queued = app.queue_events(events)?;
            Ok(json!({ "queued": queued, "pending": app.synthetic_len() }))
        }
        "ui.drag" => {
            // `from`/`to` pairs, or the x0/y0/x1/y1 scalars.
            let pair = |p: &Value, key: &str, x: &str, y: &str| -> Result<egui::Pos2, String> {
                if let Some(pos) = point_pair(p, key)? {
                    return Ok(pos);
                }
                let bad = || format!("missing `{key}` (or `{x}` and `{y}`)");
                let get = |k: &str| {
                    p.get(k)
                        .and_then(Value::as_f64)
                        .filter(|v| v.is_finite() && v.abs() <= MAX_POINT)
                };
                Ok(egui::pos2(
                    get(x).ok_or_else(bad)? as f32,
                    get(y).ok_or_else(bad)? as f32,
                ))
            };
            let from = pair(p, "from", "x0", "y0")?;
            let to = pair(p, "to", "x1", "y1")?;
            let button = pointer_button(text(p, "button")?)?;
            let modifiers = modifiers(p);
            let steps = number_in(p, "steps", 1.0..=64.0)?.unwrap_or(8.0) as usize;
            let mut events = vec![
                egui::Event::PointerMoved(from),
                button_event(from, button, true, modifiers),
            ];
            for step in 1..=steps {
                let t = step as f32 / steps as f32;
                events.push(egui::Event::PointerMoved(from + (to - from) * t));
            }
            events.push(button_event(to, button, false, modifiers));
            let queued = app.queue_events(events)?;
            Ok(json!({ "queued": queued, "pending": app.synthetic_len() }))
        }
        "ui.scroll" => {
            let lines = number_in(p, "delta", -100.0..=100.0)?.ok_or("missing `delta`")?;
            let mut events = Vec::new();
            if p.get("x").is_some() || p.get("y").is_some() {
                events.push(egui::Event::PointerMoved(position(p)?));
            }
            events.push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(0.0, lines as f32),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: modifiers(p),
            });
            let queued = app.queue_events(events)?;
            Ok(json!({ "queued": queued, "pending": app.synthetic_len() }))
        }
        "ui.key" => {
            let name = text(p, "key")?.ok_or("missing `key`")?;
            let key = key_from(name).ok_or_else(|| format!("unknown key `{name}`"))?;
            let modifiers = modifiers(p);
            let pressed = boolean(p, "pressed")?.unwrap_or(true);
            let mut events = vec![key_event(key, pressed, modifiers)];
            if pressed {
                // A tap: egui reads the release as the end of the press.
                events.push(key_event(key, false, modifiers));
            }
            let queued = app.queue_events(events)?;
            Ok(json!({ "queued": queued, "pending": app.synthetic_len() }))
        }
        "ui.render" => {
            let path = text(p, "path")?
                .filter(|s| !s.trim().is_empty())
                .ok_or("missing `path`")?;
            let validated = app.check_control_write_path(std::path::Path::new(path.trim()))?;
            let width = index_at(p, "width", MAX_RENDER + 1)?.unwrap_or(RENDER_DEFAULT[0]);
            let height = index_at(p, "height", MAX_RENDER + 1)?.unwrap_or(RENDER_DEFAULT[1]);
            if width == 0 || height == 0 {
                return Err(format!(
                    "`width` and `height` must be from 1 to {MAX_RENDER}"
                ));
            }
            let view = index_at(p, "view", 4)?.unwrap_or_else(|| app.active_view());
            let mode = match text(p, "mode")? {
                None => app.display().analysis,
                Some(name) => analysis_from(name).ok_or_else(|| {
                    format!("`mode` must be shaded, zebra, curvature or draft, not `{name}`")
                })?,
            };
            let png = render_png(app, width, height, view, mode)?;
            let bytes = png.len();
            seacraft_core::io::write_atomic(&validated, &png)
                .map_err(|e| format!("{}: {e}", validated.display()))?;
            app.status_note(format!(
                "rendered {view} to {} ({width}×{height})",
                validated.display()
            ));
            Ok(
                json!({ "path": validated.to_string_lossy(), "width": width, "height": height, "bytes": bytes }),
            )
        }
        "model.load_demo" => {
            let symmetric = boolean(p, "symmetric")?.unwrap_or(false);
            app.load_demo_shape(symmetric);
            Ok(json!({
                "symmetric": symmetric,
                "points": app.control_point_count(),
                "faces": app.face_count(),
                "layers": app.layer_count(),
            }))
        }
        "model.example" => {
            let name = text(p, "name")?
                .filter(|s| !s.trim().is_empty())
                .ok_or("missing `name`")?;
            let kind = seacraft_core::examples::Example::from_slug(name)?;
            app.open_example(kind)?;
            Ok(json!({
                "name": kind.slug(),
                "title": kind.title(),
                "kg": app.kg(),
                "draft": app.hydro_options().draft,
                "points": app.control_point_count(),
                "faces": app.face_count(),
                "layers": app.layer_count(),
            }))
        }
        "model.generate" => {
            use seacraft_core::parametric::{HullKind, HullSpec};
            let kind = match text(p, "kind")? {
                Some(k) => k.parse::<HullKind>()?,
                None => HullKind::Displacement,
            };
            let mut spec = HullSpec::default_for(kind);
            if let Some(v) = number(p, "lwl")? {
                spec.lwl = v;
            }
            if let Some(v) = number(p, "beam")? {
                spec.beam = v;
            }
            if let Some(v) = number(p, "draft")? {
                spec.draft = v;
            }
            if let Some(v) = number(p, "depth")? {
                spec.depth = v;
            }
            if let Some(v) = number(p, "cb")? {
                spec.cb = Some(v);
            }
            if let Some(v) = number(p, "lcb_frac")?.or(number(p, "lcb")?) {
                spec.lcb_frac = Some(v);
            }
            if let Some(v) = number(p, "deadrise_deg")?.or(number(p, "deadrise")?) {
                spec.deadrise_deg = v;
            }
            if let Some(v) = number(p, "transom_frac")?.or(number(p, "transom")?) {
                spec.transom_frac = v;
            }
            if let Some(v) = index_at(p, "stations", 66)? {
                spec.stations = v;
            }
            if let Some(v) = index_at(p, "points_per_station", 34)? {
                spec.points_per_station = v;
            }
            reply(commands::generate(app, &spec)?)
        }
        "model.open" => {
            let path = text(p, "path")?
                .filter(|s| !s.trim().is_empty())
                .ok_or("missing `path`")?;
            let validated = app.check_control_read_path(std::path::Path::new(path.trim()))?;
            app.open_model(&validated)?;
            Ok(json!({
                "path": app.path().map(|p| p.to_string_lossy().to_string()),
                "points": app.control_point_count(),
                "faces": app.face_count(),
            }))
        }
        "model.save" => {
            let path = text(p, "path")?
                .filter(|s| !s.trim().is_empty())
                .ok_or("missing `path`")?;
            let path = std::path::PathBuf::from(path.trim());
            let validated = app.check_control_write_path(&path)?;
            app.write_model(&validated)?;
            Ok(json!({ "path": validated.to_string_lossy(), "dirty": app.is_dirty() }))
        }
        "project.get" => serde_json::to_value(app.project()).map_err(|e| e.to_string()),
        "project.set" => {
            let value = p.get("project").ok_or("missing `project`")?;
            let project = seacraft_core::project::Project::from_json(&value.to_string())?;
            app.set_project(project);
            Ok(json!({ "dirty": app.is_dirty(), "empty": app.project().is_empty() }))
        }
        "model.export" => {
            let path = text(p, "path")?
                .filter(|s| !s.trim().is_empty())
                .ok_or("missing `path`")?;
            let format = text(p, "format")?.ok_or("missing `format`")?;
            let kind = export_kind(format).ok_or_else(|| {
                format!(
                    "`format` must be obj, stl, 3mf, ply, html, svg, dxf, igs or offsets_pdf, \
                     not `{format}`"
                )
            })?;
            if kind == crate::app::ExportKind::OffsetsPdf {
                // The table's own counts; the linesplan's drawing options do not apply.
                for key in ["buttocks", "waterlines", "combs", "comb_scale"] {
                    if !matches!(p.get(key), None | Some(Value::Null)) {
                        return Err(format!(
                            "`{key}` applies to the linesplan formats (svg, dxf, igs), not \
                             offsets_pdf: it takes `stations`, `waterline_steps`, \
                             `buttock_steps`, `level`, `imperial` and `locale`"
                        ));
                    }
                }
                let defaults = commands::OffsetsParams::default();
                let params = commands::OffsetsParams {
                    level: level_arg(p)?,
                    stations: whole_opt(p, "stations", 2..=200)?.unwrap_or(defaults.stations),
                    waterline_steps: whole_opt(p, "waterline_steps", 1..=50)?
                        .unwrap_or(defaults.waterline_steps),
                    buttock_steps: whole_opt(p, "buttock_steps", 1..=50)?
                        .unwrap_or(defaults.buttock_steps),
                    waterlines: None,
                    buttocks: None,
                };
                let imperial = boolean(p, "imperial")?.unwrap_or(false);
                let locale = opt_locale(p)?.unwrap_or(seacraft_core::i18n::Locale::En);
                let path = std::path::PathBuf::from(path.trim());
                let validated = app.check_control_write_path(&path)?;
                let pages = app.write_offsets_pdf_locale(&validated, &params, imperial, locale)?;
                let bytes = std::fs::metadata(&validated).map(|m| m.len()).unwrap_or(0);
                return Ok(json!({
                    "path": validated.to_string_lossy(),
                    "format": "offsets_pdf",
                    "bytes": bytes,
                    "pages": pages,
                    "stations": params.stations,
                    "imperial": imperial,
                }));
            }
            for key in ["imperial", "waterline_steps", "buttock_steps"] {
                if !matches!(p.get(key), None | Some(Value::Null)) {
                    return Err(format!("`{key}` applies to offsets_pdf, not `{format}`"));
                }
            }
            let locale = opt_locale(p)?;
            if locale.is_some() && !kind.is_linesplan() {
                return Err(format!(
                    "`locale` applies to the linesplan formats (svg, dxf, igs) and offsets_pdf, not `{format}`"
                ));
            }
            // Optional linesplan options; each one omitted keeps the
            // viewports' setting (the export the File menu writes).
            let stations = whole_opt(p, "stations", 1..=200)?;
            let buttocks = whole_opt(p, "buttocks", 0..=200)?;
            let waterlines = whole_opt(p, "waterlines", 0..=200)?;
            let combs = boolean(p, "combs")?;
            let comb_scale = number(p, "comb_scale")?;
            let level = level_arg(p)?;
            let given = stations.is_some()
                || buttocks.is_some()
                || waterlines.is_some()
                || combs.is_some()
                || comb_scale.is_some()
                || level.is_some()
                || locale.is_some();
            if given && !kind.is_linesplan() {
                return Err(format!(
                    "`stations`, `buttocks`, `waterlines`, `combs`, `comb_scale` and `level` \
                     apply to the linesplan formats (svg, dxf, igs), not `{format}`"
                ));
            }
            // A linesplan always gets explicit options, so an omitted `locale` means English
            // here as in every other document tool, not the window's language.
            let linesplan = (given || kind.is_linesplan()).then(|| {
                let mut o = app
                    .display()
                    .section_options(app.subdivision_level(), app.subdivision_mode());
                o.stations = stations.unwrap_or(o.stations);
                o.buttocks = buttocks.unwrap_or(o.buttocks);
                o.waterlines = waterlines.unwrap_or(o.waterlines);
                o.combs = combs.unwrap_or(o.combs);
                o.comb_scale = comb_scale.unwrap_or(o.comb_scale);
                o.level = level.unwrap_or(o.level);
                o.locale = locale.unwrap_or(seacraft_core::i18n::Locale::En);
                o
            });
            let path = std::path::PathBuf::from(path.trim());
            let validated = app.check_control_write_path(&path)?;
            app.write_export_with(kind, &validated, linesplan)?;
            let bytes = std::fs::metadata(&validated).map(|m| m.len()).unwrap_or(0);
            let mut out = json!({
                "path": validated.to_string_lossy(),
                "format": format.to_ascii_lowercase(),
                "bytes": bytes,
            });
            if kind.is_linesplan() {
                let o = linesplan.unwrap_or_else(|| {
                    app.display()
                        .section_options(app.subdivision_level(), app.subdivision_mode())
                });
                out["stations"] = json!(o.stations);
                out["buttocks"] = json!(o.buttocks);
                out["waterlines"] = json!(o.waterlines);
                out["combs"] = json!(o.combs);
                out["comb_scale"] = json!(o.comb_scale);
                out["level"] = json!(o.level);
            }
            Ok(out)
        }
        "point.move" => {
            if app.surface().is_none() {
                return Err("no model loaded".into());
            }
            let count = app.control_point_count();
            let index = index_at(p, "index", count.max(1))?.ok_or("missing `index`")?;
            if index >= count {
                return Err(format!(
                    "`index` must be from 0 to {}",
                    count.saturating_sub(1)
                ));
            }
            let current = app
                .surface()
                .map(|s| s.points[index].p)
                .unwrap_or(Vec3::ZERO);
            let target = match (p.get("xyz"), p.get("delta")) {
                (Some(v), None) if !v.is_null() => triple(v, "xyz")?,
                (None | Some(Value::Null), Some(v)) if !v.is_null() => {
                    current + triple(v, "delta")?
                }
                _ => return Err("give `xyz` [x, y, z] or `delta` [dx, dy, dz]".into()),
            };
            let connected = connected_arg(p)?;
            let connected_ref = connected
                .as_ref()
                .map(|(preset, reach_m)| (preset, *reach_m));
            // The Inspector's path: one undo step, the symmetric-layer clamp
            // (y >= 0), the geometry marked changed.
            let (target, clamped, moved) = app.move_point_with(index, target, connected_ref)?;
            Ok(json!({
                "index": index,
                "point": [target.x, target.y, target.z],
                "clamped": clamped,
                "moved": moved,
                "undo_len": app.undo_len(),
            }))
        }
        "points.move" => {
            if app.surface().is_none() {
                return Err("no model loaded".into());
            }
            let count = app.control_point_count();
            let list = p
                .get("points")
                .and_then(Value::as_array)
                .filter(|a| !a.is_empty())
                .ok_or("`points` must be a non-empty array of control point indices")?;
            let mut seeds = Vec::with_capacity(list.len());
            for value in list {
                let idx = value
                    .as_f64()
                    .filter(|x| x.is_finite() && x.fract() == 0.0 && *x >= 0.0 && *x < count as f64)
                    .ok_or_else(|| {
                        format!(
                            "a `points` index must be from 0 to {}",
                            count.saturating_sub(1)
                        )
                    })? as usize;
                seeds.push(idx);
            }
            let delta_val = p
                .get("delta")
                .filter(|v| !v.is_null())
                .ok_or("missing `delta` [dx, dy, dz]")?;
            let delta = triple(delta_val, "delta")?;
            if delta.x.abs() > 1.0e6 || delta.y.abs() > 1.0e6 || delta.z.abs() > 1.0e6 {
                return Err("`delta` must be three finite numbers within 1000 km".into());
            }
            let connected = connected_arg(p)?;
            let connected_ref = connected
                .as_ref()
                .map(|(preset, reach_m)| (preset, *reach_m));
            let moved = app.move_points_with(&seeds, delta, connected_ref)?;
            Ok(json!({
                "moved": moved,
            }))
        }
        "points.select" => {
            if app.surface().is_none() {
                return Err("no model loaded".into());
            }
            let count = app.control_point_count();
            let list = p
                .get("points")
                .and_then(Value::as_array)
                .ok_or("`points` must be an array of control point indices")?;
            let mut indices = Vec::with_capacity(list.len());
            for value in list {
                let idx = value
                    .as_f64()
                    .filter(|x| x.is_finite() && x.fract() == 0.0 && *x >= 0.0 && *x < count as f64)
                    .ok_or_else(|| {
                        format!(
                            "a `points` index must be from 0 to {}",
                            count.saturating_sub(1)
                        )
                    })? as usize;
                indices.push(idx);
            }
            commands::select_points(app, &indices)
        }
        "points.select_line" => {
            if app.surface().is_none() {
                return Err("no model loaded".into());
            }
            let kind = match p.get("kind").and_then(Value::as_str) {
                Some("station") => seacraft_core::netlines::LineKind::Transverse,
                Some("lengthwise") => seacraft_core::netlines::LineKind::Lengthwise,
                _ => return Err("`kind` must be \"station\" or \"lengthwise\"".into()),
            };
            commands::select_line(app, kind)
        }
        "edge.crease" => {
            let count = app.surface().ok_or("no model loaded")?.points.len();
            let list = p
                .get("edge")
                .and_then(Value::as_array)
                .filter(|a| a.len() == 2)
                .ok_or("`edge` must be [a, b] control point indices")?;
            let mut edge = [0usize; 2];
            for (slot, value) in edge.iter_mut().zip(list) {
                *slot = value
                    .as_f64()
                    .filter(|x| x.is_finite() && x.fract() == 0.0 && *x >= 0.0 && *x < count as f64)
                    .ok_or_else(|| {
                        format!(
                            "an `edge` index must be from 0 to {}",
                            count.saturating_sub(1)
                        )
                    })? as usize;
            }
            let crease = boolean(p, "crease")?.unwrap_or(true);
            reply(commands::set_crease(
                app,
                &commands::CreaseParams { edge, crease },
            )?)
        }
        "hydro.compute" => {
            apply_hydro_inputs(app, p)?;
            app.recompute_hydrostatics();
            let result = serde_json::to_value(app.hydrostatics()).unwrap_or(Value::Null);
            Ok(json!({
                "draft": app.hydro_options().draft,
                "trim": app.hydro_options().trim,
                "heel_deg": app.hydro_options().heel_deg,
                "kg": app.kg(),
                "free_trim": app.free_trim(),
                "lcg": app.lcg(),
                "result": result,
            }))
        }
        "hydro.trim" => {
            // Read-only: a scan is a report, not an edit.
            let defaults = commands::TrimScanParams::default();
            let draft = number_in(p, "draft", 0.001..=1.0e3)?;
            let level = level_arg(p)?;
            let speed_kn = number(p, "speed_kn")?.ok_or("hydro.trim: give `speed_kn`")?;
            let from = number_in(p, "from", -5.0..=5.0)?.unwrap_or(defaults.from);
            let to = number_in(p, "to", -5.0..=5.0)?.unwrap_or(defaults.to);
            let steps = match p.get("steps") {
                None | Some(Value::Null) => defaults.steps,
                Some(_) => number_in(p, "steps", 2.0..=200.0)?
                    .map(|n| n.round() as usize)
                    .unwrap_or(defaults.steps),
            };
            let hold_volume = boolean(p, "hold_volume")?.unwrap_or(defaults.hold_volume);
            let params = commands::TrimScanParams {
                draft,
                level,
                speed_kn,
                from,
                to,
                steps,
                hold_volume,
            };
            reply_app(commands::trim_scan(app, &params)?)
        }
        "hydro.table" => {
            // Read-only: a table is a report, not an edit.
            let to = number_in(p, "to", 0.001..=1.0e3)?;
            let level = level_arg(p)?;
            let drafts = numbers(p, "drafts")?;
            let defaults = commands::HydroTableParams::default();
            // `steps` only matters (and is only checked) without `drafts`.
            let steps = match p.get("steps") {
                _ if drafts.is_some() => defaults.steps,
                None | Some(Value::Null) => defaults.steps,
                Some(_) => number_in(p, "steps", 1.0..=200.0)?
                    .map(|n| n.round() as usize)
                    .unwrap_or(defaults.steps),
            };
            let params = commands::HydroTableParams {
                to,
                level,
                drafts,
                steps,
            };
            reply_app(commands::hydro_table(app, &params)?)
        }
        "stability.cross_curves"
            if ["heels", "displacements", "draft", "trim", "level"]
                .iter()
                .any(|k| p.get(k).is_some_and(|v| !v.is_null())) =>
        {
            explicit_cross_curves(app, p)
        }
        "stability.cross_curves" => {
            apply_stability_inputs(app, p)?;
            if app.kg().is_none() {
                return Err("stability.cross_curves: set KG first (pass `kg`)".into());
            }
            app.compute_cross_curves();
            let curves = app
                .cross_curves()
                .map(|c| serde_json::to_value(c).unwrap_or(Value::Null))
                .unwrap_or(Value::Null);
            let longest = app
                .cross_curves()
                .map(|c| c.iter().map(|x| x.points.len()).max().unwrap_or(0))
                .unwrap_or(0);
            let imo = match app.cross_curves() {
                Some(c) if longest > 0 => serde_json::to_value(
                    seacraft_core::stability::evaluate_imo_criteria(c, 2.min(longest - 1)),
                )
                .unwrap_or(Value::Null),
                _ => Value::Null,
            };
            Ok(json!({
                "kg": app.kg(),
                "free_trim": app.free_trim(),
                "lcg": app.lcg(),
                "curves": curves,
                "imo": imo,
            }))
        }
        "stability.loading_condition" | "loading_condition" => {
            let cond: seacraft_core::loading::LoadingCondition = if let Some(case_val) =
                p.get("case").filter(|v| !v.is_null())
            {
                serde_json::from_value(case_val.clone())
                    .map_err(|e| format!("stability.loading_condition: invalid `case`: {e}"))?
            } else if let Some(path) = text(p, "case_path")?.filter(|s| !s.trim().is_empty()) {
                let validated = app.check_control_read_path(std::path::Path::new(path.trim()))?;
                let contents = std::fs::read_to_string(&validated).map_err(|e| {
                    format!(
                        "stability.loading_condition: cannot read {}: {e}",
                        validated.display()
                    )
                })?;
                serde_json::from_str(&contents).map_err(|e| {
                    format!(
                        "stability.loading_condition: invalid JSON in {}: {e}",
                        validated.display()
                    )
                })?
            } else {
                return Err("stability.loading_condition: give `case` or `case_path`".into());
            };
            seacraft_core::loading::validate(&cond)
                .map_err(|e| format!("stability.loading_condition: {e}"))?;
            let level = match p.get("level") {
                None | Some(Value::Null) => app.subdivision_level(),
                Some(_) => number_in(p, "level", 0.0..=6.0)?
                    .map(|l| l.round() as u8)
                    .unwrap_or_else(|| app.subdivision_level()),
            };
            let surface = app
                .surface()
                .ok_or_else(|| "stability.loading_condition: no model is loaded".to_string())?;
            let mut opts = app.hydro_options().clone();
            opts.subdivision = seacraft_core::subdiv::SubdivisionOptions {
                level,
                mode: app.subdivision_mode(),
            };
            let res = seacraft_core::loading::evaluate(surface, &opts, &cond);
            let mut v = serde_json::to_value(&res).map_err(|e| e.to_string())?;
            if let Some(o) = v.as_object_mut() {
                o.insert("backend".into(), json!("app"));
            }
            Ok(v)
        }
        "loading.put_item" => put_loading_item(app, p),
        "loading.compute" => {
            let name = text(p, "name")?;
            let res = app.compute_loading_blocking(name)?;
            serde_json::to_value(res).map_err(|e| e.to_string())
        }
        "damage.compute" => {
            let name = text(p, "name")?;
            let res = app.compute_damage_blocking(name)?;
            serde_json::to_value(res).map_err(|e| e.to_string())
        }
        "stability.weather" | "weather_criterion" => {
            let mut opts = app.hydro_options().clone();
            if let Some(d) = number_in(p, "draft", 0.001..=1.0e3)? {
                opts.draft = d;
            }
            if let Some(t) = number_in(p, "trim", -100.0..=100.0)? {
                opts.trim = t;
            }
            let level = match p.get("level") {
                None | Some(Value::Null) => app.subdivision_level(),
                Some(_) => number_in(p, "level", 0.0..=6.0)?
                    .map(|l| l.round() as u8)
                    .unwrap_or_else(|| app.subdivision_level()),
            };
            opts.subdivision = seacraft_core::subdiv::SubdivisionOptions {
                level,
                mode: app.subdivision_mode(),
            };
            let kg = match p.get("kg") {
                None | Some(Value::Null) => app
                    .kg()
                    .ok_or_else(|| "stability.weather: set KG first (or pass `kg`)".to_string())?,
                Some(_) => number_in(p, "kg", 0.0..=1.0e3)?
                    .ok_or_else(|| "stability.weather: `kg` must be >= 0".to_string())?,
            };
            let lcg = number_in(p, "lcg", -1.0e4..=1.0e4)?;
            let free = boolean(p, "free_trim")?.unwrap_or_else(|| app.free_trim()) || lcg.is_some();
            let bilge = match text(p, "bilge")? {
                None => {
                    if let Some(ak) = number_in(p, "bilge_keel_area_m2", 0.0..=1.0e4)? {
                        seacraft_core::weather::BilgeKind::Keels { area_m2: ak }
                    } else {
                        seacraft_core::weather::BilgeKind::Round
                    }
                }
                Some("keels") => {
                    let ak = number_in(p, "bilge_keel_area_m2", 0.0..=1.0e4)?.unwrap_or(0.0);
                    seacraft_core::weather::BilgeKind::Keels { area_m2: ak }
                }
                Some(s) => seacraft_core::weather::BilgeKind::parse(s)
                    .map_err(|e| format!("stability.weather: {e}"))?,
            };
            let windage_extra: Vec<seacraft_core::weather::WindageItem> =
                match p.get("windage_extra") {
                    // As a loading condition does: the project's windage.
                    None | Some(Value::Null) => app.project().windage.clone(),
                    Some(v) => serde_json::from_value(v.clone())
                        .map_err(|e| format!("stability.weather: invalid `windage_extra`: {e}"))?,
                };
            for w in &windage_extra {
                if !w.area_m2.is_finite() || w.area_m2 < 0.0 || !w.z_centroid.is_finite() {
                    return Err(format!(
                        "stability.weather: windage item `{}` must have finite `area_m2 >= 0` and `z_centroid`",
                        w.name
                    ));
                }
            }
            let downflooding_deg = match p.get("downflooding_deg") {
                None | Some(Value::Null) => None,
                Some(_) => Some(number_in(p, "downflooding_deg", 0.001..=180.0)?.ok_or_else(
                    || "stability.weather: `downflooding_deg` must be in (0, 180]".to_string(),
                )?),
            };
            let wind_pressure_pa = match p.get("wind_pressure_pa") {
                None | Some(Value::Null) => seacraft_core::weather::DEFAULT_WIND_PRESSURE_PA,
                Some(_) => number_in(p, "wind_pressure_pa", 0.0..=1.0e5)?.ok_or_else(|| {
                    "stability.weather: `wind_pressure_pa` must be >= 0".to_string()
                })?,
            };
            let surface = app
                .surface()
                .ok_or_else(|| "stability.weather: no model is loaded".to_string())?;
            let hull = seacraft_core::hydro::Hull::new(surface, opts.subdivision);
            let lcg_x =
                if free {
                    Some(lcg.or_else(|| app.lcg()).unwrap_or_else(|| {
                        seacraft_core::stability::upright_lcb(&hull, opts.draft)
                    }))
                } else {
                    None
                };
            let cond = seacraft_core::stability::StabilityCondition {
                kg,
                trim: opts.trim,
                lcg_x,
            };
            let w_input = seacraft_core::weather::WeatherInput {
                windage_extra,
                bilge,
                downflooding_deg,
                wind_pressure_pa,
            };
            let res = seacraft_core::weather::evaluate_hull_weather(&hull, &opts, &cond, &w_input);
            let mut v = serde_json::to_value(&res).map_err(|e| e.to_string())?;
            if let Some(o) = v.as_object_mut() {
                o.insert("backend".into(), json!("app"));
            }
            Ok(v)
        }
        "stability.damage_stability" | "damage_stability" => {
            let case: seacraft_core::damage::DamageCase = if let Some(case_val) =
                p.get("case").filter(|v| !v.is_null())
            {
                serde_json::from_value(case_val.clone())
                    .map_err(|e| format!("stability.damage_stability: invalid `case`: {e}"))?
            } else if let Some(path) = text(p, "case_path")?.filter(|s| !s.trim().is_empty()) {
                let validated = app.check_control_read_path(std::path::Path::new(path.trim()))?;
                let contents = std::fs::read_to_string(&validated).map_err(|e| {
                    format!(
                        "stability.damage_stability: cannot read {}: {e}",
                        validated.display()
                    )
                })?;
                serde_json::from_str(&contents).map_err(|e| {
                    format!(
                        "stability.damage_stability: invalid JSON in {}: {e}",
                        validated.display()
                    )
                })?
            } else {
                return Err("stability.damage_stability: give `case` or `case_path`".into());
            };
            seacraft_core::damage::validate(&case)
                .map_err(|e| format!("stability.damage_stability: {e}"))?;
            let level = match p.get("level") {
                None | Some(Value::Null) => app.subdivision_level(),
                Some(_) => number_in(p, "level", 0.0..=6.0)?
                    .map(|l| l.round() as u8)
                    .unwrap_or_else(|| app.subdivision_level()),
            };
            let surface = app
                .surface()
                .ok_or_else(|| "stability.damage_stability: no model is loaded".to_string())?;
            let mut opts = app.hydro_options().clone();
            opts.subdivision = seacraft_core::subdiv::SubdivisionOptions {
                level,
                mode: app.subdivision_mode(),
            };
            let res = seacraft_core::damage::evaluate(surface, &opts, &case)
                .map_err(|e| format!("stability.damage_stability: {e}"))?;
            let mut v = serde_json::to_value(&res).map_err(|e| e.to_string())?;
            if let Some(o) = v.as_object_mut() {
                o.insert("backend".into(), json!("app"));
            }
            Ok(v)
        }
        "seakeeping.compute" | "seakeeping_raos" => {
            let surface = app
                .surface()
                .ok_or_else(|| "seakeeping.compute: no model is loaded".to_string())?;
            let draft =
                match number_in(p, "draft", 0.001..=1.0e4)? {
                    Some(d) => d,
                    None if surface.settings.draft > 0.0 => surface.settings.draft,
                    None => return Err(
                        "seakeeping.compute: draft must be specified or set in project settings"
                            .into(),
                    ),
                };
            let speed_kn = number(p, "speed_kn")?
                .or(number(p, "speed")?)
                .unwrap_or(0.0);
            let kg = number(p, "kg")?
                .or(app.kg())
                .ok_or("seakeeping.compute: set KG first (or pass `kg`)")?;
            let kyy = number(p, "kyy")?;
            let stations = number_in(p, "stations", 3.0..=200.0)?
                .map(|n| n.round() as usize)
                .unwrap_or(21);
            let lambda_min = number(p, "lambda_min")?;
            let lambda_max = number(p, "lambda_max")?;
            let points = number_in(p, "points", 1.0..=500.0)?.map(|n| n.round() as usize);
            let transom_terms = boolean(p, "transom_terms")?.unwrap_or(true);

            let spec = seacraft_core::seakeeping::SeakeepingSpec {
                draft,
                speed_kn,
                kg,
                kyy,
                stations,
                lambda_min,
                lambda_max,
                points,
                transom_terms,
                ..Default::default()
            };

            let rep = seacraft_core::seakeeping::head_sea_raos(surface, &spec)
                .map_err(|e| format!("seakeeping.compute: {e}"))?;

            let mut v = serde_json::to_value(&rep).map_err(|e| e.to_string())?;
            if let Some(o) = v.as_object_mut() {
                o.insert("backend".into(), json!("app"));
            }
            Ok(v)
        }
        "seakeeping.irregular" | "seakeeping_irregular" => {
            let surface = app
                .surface()
                .ok_or_else(|| "seakeeping.irregular: no model is loaded".to_string())?;
            let spec =
                seacraft_core::seastate::IrregularSpec::from_params(p, surface.settings.draft)
                    .map_err(|e| format!("seakeeping.irregular: {e}"))?;
            let rep = seacraft_core::seastate::irregular_head_sea(surface, &spec)
                .map_err(|e| format!("seakeeping.irregular: {e}"))?;
            let mut v = serde_json::to_value(&rep).map_err(|e| e.to_string())?;
            if let Some(o) = v.as_object_mut() {
                o.insert("backend".into(), json!("app"));
            }
            Ok(v)
        }
        "layer.list" => reply(commands::list_layers(app)?),
        "layer.add" => {
            let name = text(p, "name")?.map(str::to_owned);
            reply(commands::add_layer(
                app,
                &commands::AddLayerParams { name },
            )?)
        }
        "layer.delete" => {
            let layer =
                layer_arg(app, p)?.ok_or("layer.delete: give `layer` (an index) or `layer_id`")?;
            let move_faces_to = index_at(p, "move_faces_to", app.layer_count())?;
            reply(commands::delete_layer(
                app,
                &commands::DeleteLayerParams {
                    layer,
                    move_faces_to,
                },
            )?)
        }
        "layer.set" => {
            const KEYS: [&str; 15] = [
                "layer",
                "layer_id",
                "name",
                "id",
                "color",
                "visible",
                "developable",
                "symmetric",
                "use_for_intersections",
                "use_in_hydrostatics",
                "show_in_linesplan",
                "density_kg_m3",
                "thickness_m",
                "move",
                "active",
            ];
            let object = p.as_object().ok_or("`params` must be a JSON object")?;
            if let Some(key) = object.keys().find(|k| !KEYS.contains(&k.as_str())) {
                return Err(format!(
                    "layer.set: unknown key `{key}` (known: {})",
                    KEYS.join(", ")
                ));
            }
            let layer =
                layer_arg(app, p)?.ok_or("layer.set: give `layer` (an index) or `layer_id`")?;
            let id = match number(p, "id")? {
                None => None,
                Some(x) if x.fract() == 0.0 && (1.0..=i32::MAX as f64).contains(&x) => {
                    Some(x as i32)
                }
                Some(_) => return Err("`id` must be a whole number from 1".into()),
            };
            let props = commands::LayerProps {
                name: text(p, "name")?.map(str::to_owned),
                id,
                color: layer_colour_arg(p)?,
                visible: boolean(p, "visible")?,
                developable: boolean(p, "developable")?,
                symmetric: boolean(p, "symmetric")?,
                use_for_intersections: boolean(p, "use_for_intersections")?,
                use_in_hydrostatics: boolean(p, "use_in_hydrostatics")?,
                show_in_linesplan: boolean(p, "show_in_linesplan")?,
                density: number(p, "density_kg_m3")?,
                thickness: number(p, "thickness_m")?,
            };
            let reorder = match text(p, "move")? {
                None => None,
                Some("up") => Some(commands::LayerDirection::Up),
                Some("down") => Some(commands::LayerDirection::Down),
                Some(_) => return Err("`move` must be \"up\" or \"down\"".into()),
            };
            let activate = boolean(p, "active")?;
            if activate == Some(false) {
                return Err("`active` can only be true (activate another layer instead)".into());
            }
            let r = commands::set_layer(
                app,
                &commands::SetLayerParams {
                    layer,
                    props,
                    reorder,
                },
            )?;
            if activate == Some(true) {
                // Not an edit: the reply's undo_len stays the same.
                return reply(commands::set_active_layer(app, r.layer)?);
            }
            reply(r)
        }
        "layer.assign_faces" => {
            let layer = layer_arg(app, p)?
                .ok_or("layer.assign_faces: give `layer` (an index) or `layer_id`")?;
            let count = app.face_count();
            let faces = match (numbers(p, "faces")?, index_at(p, "face", count)?) {
                (Some(list), None) => list
                    .into_iter()
                    .map(|x| {
                        (x.fract() == 0.0 && x >= 0.0 && x < count as f64)
                            .then_some(x as usize)
                            .ok_or_else(|| {
                                format!(
                                    "a `faces` entry must be a whole number from 0 to {}",
                                    count.saturating_sub(1)
                                )
                            })
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                (None, Some(face)) => vec![face],
                (None, None) => {
                    return Err("layer.assign_faces: give `faces` (a list) or `face`".into())
                }
                (Some(_), Some(_)) => {
                    return Err("layer.assign_faces: give `faces` or `face`, not both".into())
                }
            };
            reply(commands::assign_faces(
                app,
                &commands::AssignFacesParams { faces, layer },
            )?)
        }
        "model.split_face" => {
            // A topology edit: snapshot first, so Ctrl+Z in the window undoes it
            // exactly like a drag does.
            let faces = app.surface().map(|s| s.faces.len()).unwrap_or(0);
            let face = index_at(p, "face", faces)?.ok_or("model.split_face: give `face`")?;
            reply(commands::split_face(
                app,
                &commands::SplitFaceParams { face },
            )?)
        }
        "model.insert_edge" => {
            let faces_total = app.surface().map(|s| s.faces.len()).unwrap_or(0);
            let face = index_at(p, "face", faces_total)?.ok_or("model.insert_edge: give `face`")?;
            let count = app.surface().map(|s| s.points.len()).unwrap_or(0);
            let a = index_at(p, "a", count)?.ok_or("model.insert_edge: give `a`")?;
            let b = index_at(p, "b", count)?.ok_or("model.insert_edge: give `b`")?;
            reply(commands::insert_edge(
                app,
                &commands::InsertEdgeParams { face, a, b },
            )?)
        }
        "curves.bonjean" => {
            // Read-only measurement of the app's own model, so an agent can
            // draw the curves the way `seacraft bonjean` does. Nothing is
            // changed: no snapshot, no dirty flag.
            let defaults = commands::BonjeanParams::default();
            let params = commands::BonjeanParams {
                level: level_arg(p)?,
                stations: number_in(p, "stations", 2.0..=200.0)?
                    .map(|n| n.round() as usize)
                    .unwrap_or(defaults.stations),
                draft_steps: number_in(p, "draft_steps", 2.0..=50.0)?
                    .map(|n| n.round() as usize)
                    .unwrap_or(defaults.draft_steps),
                drafts: numbers(p, "drafts")?,
            };
            reply_app(commands::bonjean(app, &params)?)
        }
        "curves.offsets" => {
            // Read-only, like curves.bonjean: no snapshot, no dirty flag.
            let defaults = commands::OffsetsParams::default();
            let params = commands::OffsetsParams {
                level: level_arg(p)?,
                stations: number_in(p, "stations", 2.0..=200.0)?
                    .map(|n| n.round() as usize)
                    .unwrap_or(defaults.stations),
                waterline_steps: number_in(p, "waterline_steps", 1.0..=50.0)?
                    .map(|n| n.round() as usize)
                    .unwrap_or(defaults.waterline_steps),
                buttock_steps: number_in(p, "buttock_steps", 1.0..=50.0)?
                    .map(|n| n.round() as usize)
                    .unwrap_or(defaults.buttock_steps),
                waterlines: numbers(p, "waterlines")?,
                buttocks: numbers(p, "buttocks")?,
            };
            reply_app(commands::offsets(app, &params)?)
        }
        "performance.compute" => {
            let surface = app
                .surface()
                .ok_or_else(|| "performance.compute: no model is loaded".to_string())?;
            let mut opts = app.hydro_options().clone();
            if let Some(d) = number_in(p, "draft", 0.001..=1.0e4)? {
                opts.draft = d;
            }
            opts.subdivision.level = match p.get("level") {
                None | Some(Value::Null) => app.subdivision_level(),
                Some(_) => number_in(p, "level", 0.0..=5.0)?
                    .map(|l| l.round() as u8)
                    .unwrap_or_else(|| app.subdivision_level()),
            };
            opts.subdivision.mode = app.subdivision_mode();

            let method = match text(p, "method")? {
                Some(m) if m.eq_ignore_ascii_case("dsyhs") => crate::app::ResistanceMethod::Dsyhs,
                Some(m)
                    if m.eq_ignore_ascii_case("savitsky") || m.eq_ignore_ascii_case("planing") =>
                {
                    crate::app::ResistanceMethod::Savitsky
                }
                Some(m) if m.eq_ignore_ascii_case("michell") => {
                    crate::app::ResistanceMethod::Michell
                }
                Some(m) if m.eq_ignore_ascii_case("holtrop") => {
                    crate::app::ResistanceMethod::Holtrop
                }
                Some(other) => return Err(format!("unknown resistance method `{other}`")),
                None => app.performance_state().method,
            };

            let speeds = match numbers(p, "speeds")? {
                Some(v) if !v.is_empty() => v,
                _ => app.performance_speeds(),
            };

            let resistance = app.compute_resistance_for(method, &speeds, &opts)?;

            let speed_kn = number(p, "speed_kn")?
                .or(number(p, "speed")?)
                .unwrap_or(app.performance_state().speed_kn);
            let kg = number(p, "kg")?
                .or(app.effective_performance_kg())
                .ok_or("performance.compute: set KG first (or pass `kg`)")?;
            let kyy = number(p, "kyy")?;
            let stations = number_in(p, "stations", 3.0..=200.0)?
                .map(|n| n.round() as usize)
                .unwrap_or(21);
            let lambda_min = number(p, "lambda_min")?;
            let lambda_max = number(p, "lambda_max")?;
            let points = number_in(p, "points", 1.0..=500.0)?
                .map(|n| n.round() as usize)
                .or(Some(app.performance_state().points));

            let spec = seacraft_core::seakeeping::SeakeepingSpec {
                draft: opts.draft,
                speed_kn,
                kg,
                kyy,
                stations,
                lambda_min,
                lambda_max,
                points,
                ..Default::default()
            };

            let rep = seacraft_core::seakeeping::head_sea_raos(surface, &spec)
                .map_err(|e| format!("performance.compute: {e}"))?;

            app.set_performance_results(resistance.clone(), rep.clone());

            let resistance_json = json!({
                "method": resistance.method,
                "rows": resistance.rows.iter().map(|r| json!({
                    "speed_kn": r.speed_kn,
                    "fn_": r.fn_,
                    "rt_kn": r.rt_kn,
                    "pe_kw": r.pe_kw,
                    "note": r.note,
                })).collect::<Vec<_>>(),
                "warnings": resistance.warnings,
                "rt_label": resistance.rt_label,
            });

            let mut rep_json = serde_json::to_value(&rep).map_err(|e| e.to_string())?;
            if let Some(o) = rep_json.as_object_mut() {
                o.insert("backend".into(), json!("app"));
            }

            Ok(json!({
                "backend": "app",
                "resistance": resistance_json,
                "raos": rep_json,
            }))
        }
        "resistance.compute" => {
            // Read-only: the resistance model measures, it does not edit.
            let mut opts = app.hydro_options().clone();
            if let Some(d) = number_in(p, "draft", 0.01..=1.0e4)? {
                opts.draft = d;
            }
            if let Some(level) = number_in(p, "level", 0.0..=6.0)? {
                opts.subdivision.level = level as u8;
            }
            let surface = app
                .surface()
                .ok_or_else(|| "resistance.compute: no model is loaded".to_string())?;
            let hull = seacraft_core::hydro::Hull::new(surface, opts.subdivision);
            let speeds = match numbers(p, "speeds")? {
                Some(v) if !v.is_empty() => v,
                _ => vec![6.0, 8.0, 10.0, 12.0, 14.0],
            };
            let method = text(p, "method")?.unwrap_or("holtrop");
            let cat_spacing = number(p, "cat_spacing")?;
            if method.eq_ignore_ascii_case("michell") {
                let grid = seacraft_core::michell::michell_grid_from_surface(
                    surface,
                    opts.draft,
                    65,
                    25,
                    opts.subdivision,
                )
                .ok_or(
                    "resistance.compute: cannot extract Michell offsets grid from hull surface",
                )?;
                let holtrop_in = seacraft_core::resistance::HoltropInput::measure(&hull, &opts);
                let form_factor = if let Some(ref h_in) = holtrop_in {
                    let r = seacraft_core::resistance::holtrop(h_in, 1.0);
                    if h_in.warnings().is_empty() {
                        r.form_factor
                    } else {
                        1.0
                    }
                } else {
                    1.0
                };
                let viscosity = if (opts.water_density - 1000.0).abs() < 25.0 {
                    seacraft_core::resistance::VISCOSITY_FRESH_WATER
                } else {
                    seacraft_core::resistance::VISCOSITY_SEA_WATER
                };
                let mopts = seacraft_core::michell::MichellOptions {
                    nx: 65,
                    nz: 25,
                    ntheta: 128,
                    catamaran_spacing: cat_spacing,
                };
                let rows = seacraft_core::michell::michell_resistance_curve(
                    &grid,
                    form_factor,
                    viscosity,
                    opts.water_density,
                    seacraft_core::resistance::GRAVITY,
                    &speeds,
                    &mopts,
                );
                let warnings = seacraft_core::michell::michell_warnings(&grid, &rows);
                return Ok(json!({
                    "backend": "app",
                    "method": "michell",
                    "cat_spacing": cat_spacing,
                    "length_wl": grid.length_wl,
                    "beam_wl": grid.beam_wl,
                    "draft": grid.draft,
                    "wetted_surface_m2": grid.wetted_surface_m2,
                    "form_factor": form_factor,
                    "warnings": warnings,
                    "speeds": rows,
                }));
            }

            if method.eq_ignore_ascii_case("dsyhs") {
                let dsyhs_in = seacraft_core::resistance::DsyhsInput::measure(&hull, &opts)
                    .ok_or("resistance.compute: cannot measure the hull for DSYHS")?;
                let mut warnings = dsyhs_in.warnings();
                let rows = seacraft_core::resistance::dsyhs_curve(&dsyhs_in, &speeds);
                for r in &rows {
                    if !(0.15..=0.75).contains(&r.fn_) {
                        warnings.push(seacraft_core::resistance::dsyhs_fn_warning(
                            r.fn_, r.speed_kn,
                        ));
                    }
                }
                return Ok(json!({
                    "backend": "app",
                    "method": "dsyhs",
                    "input": dsyhs_in,
                    "warnings": warnings,
                    "speeds": rows,
                }));
            }

            let mut input = seacraft_core::resistance::HoltropInput::measure(&hull, &opts)
                .ok_or("resistance.compute: cannot measure the hull")?;
            input.c_stern = number(p, "cstern")?.unwrap_or(0.0);
            input.bulb_area_m2 = number(p, "bulb_area")?.unwrap_or(0.0).max(0.0);
            input.bulb_centre_z = number(p, "bulb_z")?.unwrap_or(0.0).max(0.0);
            let rows = seacraft_core::resistance::curve(&input, &speeds);
            let diameter = number(p, "propeller_diameter")?.unwrap_or(0.0).max(0.0);
            let propulsion: Vec<seacraft_core::resistance::Propulsion> = if diameter > 0.0 {
                let propeller = seacraft_core::resistance::Propeller {
                    diameter_m: diameter,
                    expanded_area_ratio: number(p, "expanded_area")?.unwrap_or(0.70),
                    open_water_efficiency: number(p, "eta_o")?.unwrap_or(0.60),
                };
                rows.iter()
                    .map(|r| {
                        let mut per_speed = input.clone();
                        per_speed.viscous_coefficient = r.viscous_coefficient;
                        per_speed.propulsion(&propeller)
                    })
                    .collect()
            } else {
                Vec::new()
            };
            Ok(json!({
                "backend": "app",
                "input": input,
                "warnings": input.warnings(),
                "speeds": rows,
                "propulsion": propulsion,
            }))
        }
        "waves.compute" => {
            // Read-only: measures, and writes files only where asked and allowed.
            let mut opts = app.hydro_options().clone();
            if let Some(level) = level_arg(p)? {
                opts.subdivision.level = level;
            }
            let args = p
                .as_object()
                .ok_or("waves.compute: parameters must be an object")?;
            let surface = app
                .surface()
                .ok_or_else(|| "waves.compute: no model is loaded".to_string())?;
            let result = seacraft_core::wave_pattern::wave_tool(
                surface,
                opts.subdivision,
                opts.draft,
                args,
                &|path| app.check_control_write_path(path),
            )
            .map_err(|e| format!("waves.compute: {e}"))?;
            reply_app(result)
        }
        "planing.compute" => {
            let mut opts = app.hydro_options().clone();
            if let Some(d) = number_in(p, "draft", 0.01..=1.0e4)? {
                opts.draft = d;
            }
            if let Some(level) = number_in(p, "level", 0.0..=6.0)? {
                opts.subdivision.level = level as u8;
            }
            let surface = app
                .surface()
                .ok_or_else(|| "planing.compute: no model is loaded".to_string())?;
            let setup = seacraft_core::planing::setup(
                surface,
                opts.subdivision,
                &opts,
                number(p, "beam")?,
                number(p, "lcg_x")?,
                number(p, "deadrise")?,
            )
            .map_err(|e| format!("planing.compute: {e}"))?;
            let speeds = match numbers(p, "speeds")? {
                Some(v) if !v.is_empty() => v,
                _ => vec![20.0, 25.0, 30.0],
            };
            let rows = seacraft_core::planing::planing_curve(&setup.hull, &speeds);
            if rows.is_empty() {
                return Err("planing.compute: no planing equilibrium at those speeds".into());
            }
            Ok(json!({ "backend": "app", "setup": setup, "speeds": rows }))
        }
        "model.transform" => {
            let mirror = match text(p, "mirror")? {
                None => None,
                Some(name) => Some(
                    seacraft_core::transform::Axis::parse(name)
                        .ok_or_else(|| format!("`mirror` must be x, y or z (got `{name}`)"))?,
                ),
            };
            let vec3 = |key: &str| -> Result<Option<Vec3>, String> {
                match p.get(key) {
                    None | Some(Value::Null) => Ok(None),
                    Some(v) => Ok(Some(triple(v, key)?)),
                }
            };
            let request = commands::TransformParams {
                lwl: number_in(p, "lwl", 0.01..=1.0e4)?,
                bwl: number_in(p, "bwl", 0.01..=1.0e4)?,
                draft: number_in(p, "draft", 0.001..=1.0e3)?,
                scale: vec3("scale")?,
                translate: vec3("translate")?.unwrap_or(Vec3::ZERO),
                mirror,
            };
            reply(commands::transform(app, &request)?)
        }
        "model.optimize" => {
            // Reshape the hull for lower resistance at a speed. It is an edit:
            // one undo snapshot, the whole optimised hull replaces the model.
            let params = p.as_object().cloned().unwrap_or_default();
            let spec = seacraft_core::optimize::OptimizeSpec::from_params(&params, app.kg())
                .map_err(|e| format!("model.optimize: {e}"))?;
            let level = level_arg(p)?;
            reply_app(commands::optimize(
                app,
                &commands::OptimizeParams { spec, level },
            )?)
        }
        "curves.unfold" => {
            // Read-only plate development: no snapshot, no dirty flag.
            let axis = match text(p, "axis")? {
                None => commands::UnfoldParams::default().axis,
                Some(name) => seacraft_core::develop::BandAxis::parse(name)
                    .ok_or_else(|| format!("`axis` must be x, y or z (got `{name}`)"))?,
            };
            let level = level_arg(p)?;
            let from = number(p, "from")?;
            let to = number(p, "to")?;
            let x_from = number(p, "x_from")?;
            let x_to = number(p, "x_to")?;
            let both_sides = boolean(p, "both_sides")?.unwrap_or(false);
            let layer = number_in(p, "layer", 0.0..=1.0e6)?.map(|n| n.round() as usize);
            let path = match text(p, "path")?.filter(|s| !s.trim().is_empty()) {
                Some(path) => {
                    Some(app.check_control_write_path(std::path::Path::new(path.trim()))?)
                }
                None => None,
            };
            let locale = opt_locale(p)?.unwrap_or(seacraft_core::i18n::Locale::En);
            let params = commands::UnfoldParams {
                axis,
                level,
                from,
                to,
                x_from,
                x_to,
                both_sides,
                layer,
                path,
                locale,
            };
            reply_app(commands::unfold(app, &params)?)
        }
        "report.design" => {
            let locale = opt_locale(p)?;
            let path_str = text(p, "path")?
                .filter(|s| !s.trim().is_empty())
                .ok_or("report.design: `path` is required")?;
            let path = std::path::PathBuf::from(path_str.trim());
            let validated = app.check_control_write_path(&path)?;
            let surface = app
                .surface()
                .ok_or_else(|| "report.design: no model loaded".to_string())?;

            let project = app.project();
            let mut opts = seacraft_core::report::ReportOptions::from_surface(surface);
            opts = project.report.apply(opts);
            if let Some(loc) = locale {
                opts.locale = loc;
            }
            if let Some(d) = number_in(p, "draft", 0.001..=1.0e3)? {
                opts.draft = d;
            }
            if let Some(kg) = number_in(p, "kg", 0.0..=1.0e3)? {
                opts.kg = kg;
            }
            if let Some(lcg) = number_in(p, "lcg", -1.0e6..=1.0e6)? {
                opts.lcg_x = Some(lcg);
            }
            if let Some(speeds) = numbers(p, "speeds_kn")?.or(numbers(p, "speeds")?) {
                if !speeds.is_empty() {
                    opts.speeds_kn = speeds;
                }
            }
            if let Some(nr) = boolean(p, "include_resistance")? {
                opts.include_resistance = nr;
            }
            if let Some(pl) = boolean(p, "include_planing")? {
                opts.include_planing = pl;
            }
            if let Some(lvl) = number_in(p, "level", 0.0..=6.0)? {
                opts.level = lvl.round() as u8;
            } else {
                opts.level = app.subdivision_level();
            }
            opts.mode = app.subdivision_mode();

            let html = seacraft_core::report::design_report_with_project(surface, &opts, project)
                .map_err(|e| format!("report.design: {e}"))?;
            seacraft_core::io::write_atomic(&validated, &html)
                .map_err(|e| format!("report.design: cannot write {}: {e}", validated.display()))?;

            let sections = seacraft_core::report::report_sections_with_project(&opts, project);

            let hull = seacraft_core::hydro::Hull::new(
                surface,
                seacraft_core::subdiv::SubdivisionOptions {
                    level: opts.level,
                    mode: opts.mode,
                },
            );
            let h_opts = seacraft_core::hydro::HydroOptions::from_surface(
                surface,
                seacraft_core::subdiv::SubdivisionOptions {
                    level: opts.level,
                    mode: opts.mode,
                },
            );
            let cond = seacraft_core::stability::StabilityCondition {
                kg: opts.kg,
                trim: 0.0,
                lcg_x: opts.lcg_x.or(Some(seacraft_core::stability::upright_lcb(
                    &hull, opts.draft,
                ))),
            };
            let target_disp =
                hull.displaced_volume(opts.draft, 0.0, 0.0) * h_opts.water_density / 1000.0;
            let curves = seacraft_core::stability::cross_curves(
                &hull,
                &opts.heels,
                &[target_disp],
                &cond,
                &h_opts,
            );
            let imo_pass = seacraft_core::stability::evaluate_imo_criteria(&curves, 0)
                .map(|c| c.passed)
                .unwrap_or(false);

            Ok(json!({
                "path": validated.to_string_lossy(),
                "bytes": html.len(),
                "sections": sections,
                "imo_pass": imo_pass,
                "imo_passed": imo_pass,
            }))
        }
        "history.mark" => {
            let mark = app.mark();
            Ok(json!({ "mark": mark }))
        }
        "history.restore" => {
            let mark = u64_arg(p, "mark")?.ok_or("missing `mark`")?;
            app.restore_mark(mark)?;
            Ok(json!({ "mark": mark, "restored": true }))
        }
        "history.forget" => {
            if let Some(mark) = u64_arg(p, "mark")? {
                app.forget_mark(mark);
            }
            Ok(json!({ "forgotten": true }))
        }
        "history.undo" => {
            app.undo();
            Ok(
                json!({ "undo_len": app.undo_len(), "can_undo": app.can_undo(), "can_redo": app.can_redo() }),
            )
        }
        "history.redo" => {
            app.redo();
            Ok(
                json!({ "undo_len": app.undo_len(), "can_undo": app.can_undo(), "can_redo": app.can_redo() }),
            )
        }
        #[cfg(test)]
        "test.panic" => panic!("deliberate control panic"),
        "app.quit" => {
            app.request_quit(ctx);
            Ok(json!({ "quitting": true }))
        }
        other => Err(format!("unknown method `{other}`")),
    }
}

/// A whole number in `range` for setting `key`.
fn whole_in(
    value: &Value,
    key: &str,
    range: std::ops::RangeInclusive<usize>,
) -> Result<usize, String> {
    value
        .as_f64()
        .filter(|x| {
            x.is_finite()
                && x.fract() == 0.0
                && (*range.start() as f64..=*range.end() as f64).contains(x)
        })
        .map(|x| x as usize)
        .ok_or_else(|| {
            format!(
                "`{key}` must be a whole number from {} to {}",
                range.start(),
                range.end()
            )
        })
}

/// An optional whole number in `range` from `key`.
fn whole_opt(
    p: &Value,
    key: &str,
    range: std::ops::RangeInclusive<usize>,
) -> Result<Option<usize>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => whole_in(v, key, range).map(Some),
    }
}

/// Everything `ui.inspect` reports.
fn inspect(app: &App) -> Value {
    let d = app.display();
    let h = app.hydro_options();
    let display = json!({
        "shaded": d.shaded,
        "wireframe": d.wireframe,
        "control_net": d.control_net,
        "points": d.points,
        "hidden_net": d.hidden_net.key(),
        "station_focus": d.station_focus,
        "waterplane": d.waterplane,
        "volumes": d.volumes,
        "windage": d.windage,
        "grid": d.grid,
        "orientation": d.orientation,
        "curves": d.curves,
        "combs": d.combs,
        "stations": d.stations,
        "buttocks": d.buttocks,
        "waterlines": d.waterlines,
        "comb_scale": d.comb_scale,
        "comb_density": d.comb_stride,
        "analysis": d.analysis.label(),
    });
    let hydro = json!({
        "draft": h.draft,
        "trim": h.trim,
        "heel_deg": h.heel_deg,
        "kg": app.kg(),
        "free_trim": app.free_trim(),
        "lcg": app.lcg(),
        "result": serde_json::to_value(app.hydrostatics()).unwrap_or(Value::Null),
    });
    let connected_presets: Vec<&str> = app
        .preset_store()
        .presets
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    json!({
        "version": seacraft_core::VERSION,
        "status": app.status(),
        "dirty": app.is_dirty(),
        "path": app.path().map(|p| p.to_string_lossy().to_string()),
        "level": app.subdivision_level(),
        "mode": mode_name(app.subdivision_mode()),
        "active_view": app.active_view(),
        "maximised": app.maximised().is_some(),
        "selected_point": app.selected(),
        "selected_points": app.selection().points(),
        "connected": app.connected().on,
        "connected_preset": app.connected().preset,
        "connected_reach_m": app.connected().reach_m,
        "connected_presets": connected_presets,
        "connected_error": app.preset_store().error,
        "selected_volume": match app.selected_volume_info() {
            Some((kind, index, name)) => json!({
                "kind": kind,
                "index": index,
                "name": name,
            }),
            None => Value::Null,
        },
        "selected_windage": match app.selected_windage_info() {
            Some((index, name)) => json!({
                "index": index,
                "name": name,
            }),
            None => Value::Null,
        },
        "undo_len": app.undo_len(),
        "start_screen": app.surface().is_none(),
        "new_design_open": app.new_design_open(),
        "requirements": serde_json::to_value(&app.project().requirements).unwrap_or(Value::Null),
        "analysis_dock": app.show_analysis(),
        "dock_tab": app.dock_tab().key(),
        "dock_wide": app.dock_wide(),
        "points": app.control_point_count(),
        "faces": app.face_count(),
        "layers": app.layer_count(),
        "active_layer": app.active_layer(),
        "picked_face": app.picked_face(),
        "display": display,
        "status_level": app.status_level().label(),
        "messages_open": app.show_messages(),
        // The newest 20 messages, newest first.
        "messages": app
            .messages()
            .entries()
            .rev()
            .take(20)
            .map(|m| json!({ "level": m.level.label(), "text": m.text, "time": m.clock() }))
            .collect::<Vec<_>>(),
        "recent_files": app
            .recent_files()
            .entries()
            .iter()
            .map(|e| json!({ "path": e.path.to_string_lossy(), "exists": e.exists }))
            .collect::<Vec<_>>(),
        "hydro": hydro,
    })
}

fn camera_json(app: &App, view: usize) -> Value {
    let camera = &app.cameras()[view];
    json!({
        "view": view,
        "kind": camera.kind.label(),
        "yaw_deg": camera.yaw.to_degrees(),
        "pitch_deg": camera.pitch.to_degrees(),
        "distance": camera.distance,
        "ortho_height": camera.ortho_height,
        "target": [camera.target.x, camera.target.y, camera.target.z],
    })
}

/// Update the floating condition from `draft`, `trim` and `heel_deg`, all
/// checked before any of them is applied.
fn apply_hydro_inputs(app: &mut App, p: &Value) -> Result<(), String> {
    let draft = number_in(p, "draft", -1_000.0..=1_000.0)?;
    let trim = number_in(p, "trim", -1_000.0..=1_000.0)?;
    let heel = number_in(p, "heel_deg", -180.0..=180.0)?;
    let kg = number_in(p, "kg", 0.0..=10_000.0)?;
    let opts = app.hydro_options_mut();
    if let Some(v) = draft {
        opts.draft = v;
    }
    if let Some(v) = trim {
        opts.trim = v;
    }
    if let Some(v) = heel {
        opts.heel_deg = v;
    }
    if let Some(v) = kg {
        app.set_kg(v);
    }
    apply_stability_inputs(app, p)
}

/// Update `kg`, `free_trim` and `lcg` (the GZ solve's condition).
fn apply_stability_inputs(app: &mut App, p: &Value) -> Result<(), String> {
    let kg = number_in(p, "kg", 0.0..=10_000.0)?;
    let free = boolean(p, "free_trim")?;
    let lcg = match p.get("lcg") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(v) => Some(Some(
            v.as_f64()
                .filter(|x| x.is_finite() && x.abs() <= MAX_CAMERA)
                .ok_or("`lcg` must be a finite number or null")?,
        )),
    };
    if let Some(kg) = kg {
        app.set_kg(kg);
    }
    if free.is_some() || lcg.is_some() {
        let free = free.unwrap_or_else(|| app.free_trim());
        let lcg = match lcg {
            Some(lcg) => lcg,
            None => app.lcg(),
        };
        app.set_free_trim(free, lcg);
    }
    Ok(())
}

/// `stability.cross_curves` with an explicit grid or condition: computed on
/// the current model exactly as the headless MCP `stability_cross_curves`
/// tool does (same defaults, same reply shape), without touching the dock.
fn explicit_cross_curves(app: &mut App, p: &Value) -> Result<Value, String> {
    use seacraft_core::stability::{
        cross_curves, default_displacements, evaluate_imo_criteria, upright_lcb, StabilityCondition,
    };
    let surface = app.surface().ok_or("no model loaded")?.clone();
    let mut base = app.hydro_options().clone();
    if let Some(d) = number(p, "draft")? {
        base.draft = d;
    }
    if let Some(t) = number(p, "trim")? {
        base.trim = t;
    }
    if let Some(level) = number_in(p, "level", 0.0..=6.0)? {
        base.subdivision.level = level as u8;
    }
    if !(base.draft.is_finite() && base.draft > 0.0) {
        return Err("`draft` must be positive".into());
    }
    let kg = number_in(p, "kg", 0.0..=10_000.0)?
        .or(app.kg())
        .ok_or("stability.cross_curves: set KG first (or pass `kg`)")?;
    let lcg = number(p, "lcg")?;
    let free = boolean(p, "free_trim")?.unwrap_or(false) || lcg.is_some();
    let hull = seacraft_core::hydro::Hull::new(&surface, base.subdivision);
    let heels = numbers(p, "heels")?
        .unwrap_or_else(|| vec![0.0, 10.0, 20.0, 30.0, 40.0, 50.0, 60.0, 75.0, 90.0]);
    if heels.is_empty() || heels.len() > 200 {
        return Err("`heels` must have 1 to 200 angles".into());
    }
    let displacements = match numbers(p, "displacements")? {
        Some(d) => d,
        None => default_displacements(
            hull.displaced_volume(base.draft, base.trim, 0.0) * base.water_density / 1000.0,
        ),
    };
    if displacements.is_empty()
        || displacements.len() > 50
        || displacements.iter().any(|d| *d <= 0.0)
    {
        return Err("`displacements` must be 1 to 50 positive tonnes".into());
    }
    let lcg_x = free.then(|| lcg.unwrap_or_else(|| upright_lcb(&hull, base.draft)));
    let cond = StabilityCondition {
        kg,
        trim: base.trim,
        lcg_x,
    };
    let curves = cross_curves(&hull, &heels, &displacements, &cond, &base);
    let imo: Vec<Value> = (0..displacements.len())
        .filter_map(|i| evaluate_imo_criteria(&curves, i))
        .filter_map(|c| serde_json::to_value(c).ok())
        .collect();
    Ok(json!({
        "condition": {
            "kg": kg,
            "trim": base.trim,
            "lcg_x": lcg_x,
            "free_to_trim": free,
        },
        "heels_deg": heels,
        "displacements_t": displacements,
        "curves": serde_json::to_value(&curves).map_err(|e| e.to_string())?,
        "imo_criteria": imo,
    }))
}

fn export_kind(format: &str) -> Option<crate::app::ExportKind> {
    use crate::app::ExportKind;
    Some(match format.to_ascii_lowercase().as_str() {
        "obj" => ExportKind::Obj,
        "stl" => ExportKind::Stl,
        "3mf" => ExportKind::ThreeMf,
        "ply" => ExportKind::Ply,
        "igs_surface" | "iges_surface" => ExportKind::HullIges,
        "html" => ExportKind::Html,
        "svg" => ExportKind::Linesplan,
        "dxf" => ExportKind::LinesplanDxf,
        "igs" | "iges" => ExportKind::LinesplanIges,
        "offsets_pdf" => ExportKind::OffsetsPdf,
        _ => return None,
    })
}

/// Render one viewport to PNG pixels with the CPU rasterizer.
fn render_png(
    app: &mut App,
    width: usize,
    height: usize,
    view: usize,
    mode: AnalysisMode,
) -> Result<Vec<u8>, String> {
    app.refresh_cache();
    let surface = app.surface().ok_or("no model loaded")?;
    let mesh = app.render_cache().ok_or("the model could not be refined")?;
    let (min, max) = crate::render::display_extents(surface);
    let (draft, trim, heel_deg) = {
        let options = app.hydro_options();
        (options.draft, options.trim, options.heel_deg)
    };
    let scene = Scene {
        surface,
        mesh,
        curves: None,
        volumes: &[],
        windage: &[],
        min,
        max,
        draft,
        trim,
        heel_deg,
        waterline: None,
        waves: None,
        waves_status: None,
    };
    let transform = app.cameras()[view].transform();
    let waterplane = app.display().waterplane;
    let (w, h, rgba) = render::raster_frame(&transform, &scene, mode, waterplane, width, height);
    seacraft_core::raster::png(w, h, &rgba).ok_or_else(|| "could not encode the PNG".to_string())
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, Write};

    use super::*;

    /// A demo model at a cheap subdivision level: these tests drive the
    /// protocol, not the refinement.
    fn demo() -> (App, egui::Context) {
        let mut app = App::headless_for_test(None);
        app.set_subdivision_level(2);
        (app, egui::Context::default())
    }

    /// One request, answered at once or, for a request a worker answers, when it does.
    fn call(app: &mut App, ctx: &egui::Context, method: &str, params: Value) -> Value {
        let (tx, rx) = mpsc::channel();
        handle(app, ctx, &ControlRequest::new(method, params, tx)).unwrap_or_else(|| {
            rx.recv_timeout(Duration::from_secs(60))
                .expect("the worker replies")
        })
    }

    /// A small box-like table of offsets, wide layout.
    const BOX_TABLE: &str = "station_x,keel,sheer,sheer_hb,wl:0.25,wl:0.5,wl:0.75
0,0,1,0.5,0.4,0.48,0.5
1,0,1,0.5,0.4,0.48,0.5
2,0,1,0.5,0.4,0.48,0.5
";

    /// Frames until `rx` has the reply a frame sends, or a time limit.
    fn frames_until_reply(app: &mut App, ctx: &egui::Context, rx: &Receiver<Value>) -> Value {
        for _ in 0..600 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| app.draw(ui));
            out.textures_delta.clear();
            if let Ok(r) = rx.recv_timeout(Duration::from_millis(50)) {
                return r;
            }
        }
        panic!("no reply");
    }

    /// `model.import_offsets` fits a hull to the table's text off the window thread and installs
    /// it as the model when a frame collects it; the draft given is converted to the net's keel.
    #[test]
    fn model_import_offsets_replaces_the_model() {
        let (mut app, ctx) = demo();
        let (tx, rx) = mpsc::channel();
        let req = ControlRequest::new(
            "model.import_offsets",
            json!({ "csv": BOX_TABLE, "rows": 8, "draft": 0.3 }),
            tx,
        );
        assert!(handle(&mut app, &ctx, &req).is_none(), "answered later");
        let inspect = call(&mut app, &ctx, "ui.inspect", json!({}));
        assert_eq!(
            inspect["ok"], true,
            "the window answers meanwhile: {inspect}"
        );
        let r = frames_until_reply(&mut app, &ctx, &rx);
        assert_eq!(r["ok"], true, "{r}");
        assert!(r["result"]["worst_m"].as_f64().is_some(), "{r}");
        assert_eq!(r["result"]["points"], json!(app.control_point_count()));
        let below = r["result"]["keel_below_table_m"]
            .as_f64()
            .expect("keel offset");
        let draft = app.surface().unwrap().settings.draft;
        assert!((draft - (0.3 + below)).abs() < 1e-12, "{draft} {below}");
        for bad in [
            json!({}),
            json!({ "csv": "station_x,keel,sheer\n" }),
            json!({ "csv": BOX_TABLE, "rows": "8" }),
            json!({ "csv": BOX_TABLE, "rows": 500 }),
            json!({ "path": 3 }),
        ] {
            let r = call(&mut app, &ctx, "model.import_offsets", bad.clone());
            assert_eq!(r["ok"], false, "{bad}: {r}");
        }
        // What only the fit can refuse comes back in the later reply.
        let (tx, rx) = mpsc::channel();
        let one = json!({ "csv": "station_x,keel,sheer,sheer_hb,wl:0.5\n1,0,1,0.5,0.4\n" });
        let req = ControlRequest::new("model.import_offsets", one, tx);
        assert!(handle(&mut app, &ctx, &req).is_none());
        let r = frames_until_reply(&mut app, &ctx, &rx);
        assert_eq!(r["ok"], false, "{r}");
        assert!(
            r["error"].as_str().unwrap_or("").contains("two stations"),
            "{r}"
        );
    }

    /// A fit overtaken by another model replaces nothing, and its reply says why.
    #[test]
    fn model_import_offsets_overtaken_replaces_nothing() {
        let (mut app, ctx) = demo();
        let (tx, rx) = mpsc::channel();
        let req = ControlRequest::new("model.import_offsets", json!({ "csv": BOX_TABLE }), tx);
        assert!(handle(&mut app, &ctx, &req).is_none());
        app.load_demo();
        let points = app.control_point_count();
        let r = frames_until_reply(&mut app, &ctx, &rx);
        assert_eq!(r["ok"], false, "{r}");
        assert!(r["error"].as_str().unwrap_or("").contains("changed"), "{r}");
        assert_eq!(app.control_point_count(), points);
    }

    /// A fit overtaken by another model is dropped at once, not when it would have finished: a
    /// new import is taken straight away, and the replies are English in a Turkish window.
    #[test]
    fn model_import_offsets_overtaken_frees_the_import_at_once() {
        let (mut app, ctx) = demo();
        app.set_locale(seacraft_core::i18n::Locale::Tr);
        let (tx, rx) = mpsc::channel();
        let req = ControlRequest::new("model.import_offsets", json!({ "csv": BOX_TABLE }), tx);
        assert!(handle(&mut app, &ctx, &req).is_none());
        app.load_demo();
        // One frame drops the stale fit and answers.
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| app.draw(ui));
        out.textures_delta.clear();
        let r = rx.try_recv().expect("answered on the next frame");
        assert!(r["error"].as_str().unwrap_or("").contains("changed"), "{r}");
        assert!(!app.import_running());
        let (tx, _rx) = mpsc::channel();
        let req = ControlRequest::new("model.import_offsets", json!({ "csv": BOX_TABLE }), tx);
        assert!(
            handle(&mut app, &ctx, &req).is_none(),
            "a new import is taken"
        );
    }

    /// A project edited while the fit runs (a loading condition added) makes the fit stale too:
    /// installing it would replace the edit.
    #[test]
    fn model_import_offsets_overtaken_by_a_project_edit_replaces_nothing() {
        let (mut app, ctx) = demo();
        let (tx, rx) = mpsc::channel();
        let req = ControlRequest::new("model.import_offsets", json!({ "csv": BOX_TABLE }), tx);
        assert!(handle(&mut app, &ctx, &req).is_none());
        let mut project = app.project().clone();
        project.requirements = Some(seacraft_core::project::Requirements::default());
        app.set_project(project);
        let points = app.control_point_count();
        let r = frames_until_reply(&mut app, &ctx, &rx);
        assert_eq!(r["ok"], false, "{r}");
        assert_eq!(app.control_point_count(), points);
    }

    /// The KG set in the dock while the fit runs is a project edit too: the fit replaces
    /// nothing.
    #[test]
    fn model_import_offsets_overtaken_by_a_kg_replaces_nothing() {
        let (mut app, ctx) = demo();
        let (tx, rx) = mpsc::channel();
        let req = ControlRequest::new("model.import_offsets", json!({ "csv": BOX_TABLE }), tx);
        assert!(handle(&mut app, &ctx, &req).is_none());
        app.set_kg(1.234);
        let points = app.control_point_count();
        let r = frames_until_reply(&mut app, &ctx, &rx);
        assert_eq!(r["ok"], false, "{r}");
        assert_eq!(app.control_point_count(), points);
        assert_eq!(app.project().kg, Some(1.234));
    }

    /// An import is one undo step: Undo brings back the model it replaced.
    #[test]
    fn model_import_offsets_is_undone_in_one_step() {
        let (mut app, ctx) = demo();
        let points = app.control_point_count();
        let (tx, rx) = mpsc::channel();
        let req = ControlRequest::new("model.import_offsets", json!({ "csv": BOX_TABLE }), tx);
        assert!(handle(&mut app, &ctx, &req).is_none());
        let r = frames_until_reply(&mut app, &ctx, &rx);
        assert_eq!(r["ok"], true, "{r}");
        assert_ne!(app.control_point_count(), points);
        app.undo();
        assert_eq!(app.control_point_count(), points);
        assert_eq!(app.surface().unwrap().settings.name, "SeaCraft 12");
    }

    /// `leave_out_problems` leaves out what the fit refuses and lists it in the reply; without
    /// it the reply is the refusal.
    #[test]
    fn model_import_offsets_leaves_out_problems() {
        let slip = "station_x,keel,sheer,sheer_hb,wl:0.25,wl:0.5,wl:0.75
0,0,1,0.5,0.4,0.48,0.5
1,0,1,0.5,0.4,0.1,0.5
2,0,1,0.5,0.4,0.48,0.5
3,0,1,0.5,0.4,0.48,0.5
";
        let (mut app, ctx) = demo();
        for (leave, ok) in [(false, false), (true, true)] {
            let (tx, rx) = mpsc::channel();
            let req = ControlRequest::new(
                "model.import_offsets",
                json!({ "csv": slip, "rows": 8, "leave_out_problems": leave }),
                tx,
            );
            assert!(handle(&mut app, &ctx, &req).is_none());
            let r = frames_until_reply(&mut app, &ctx, &rx);
            assert_eq!(r["ok"], ok, "{r}");
            if ok {
                assert_eq!(
                    r["result"]["left_out"][0]["leave_out"]["kind"],
                    json!("reading"),
                    "{r}"
                );
            }
        }
        let r = call(
            &mut app,
            &ctx,
            "model.import_offsets",
            json!({ "csv": slip, "leave_out_problems": "yes" }),
        );
        assert_eq!(r["ok"], false, "{r}");
    }

    /// A builder request is answered by a worker: the window answers other requests
    /// meanwhile, and the reply arrives on the request's own channel.
    #[test]
    fn a_builder_request_leaves_the_window_free() {
        let (mut app, ctx) = demo();
        let dir = std::env::temp_dir().join(format!("seacraft-later-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        app.set_control_roots(seacraft_core::control_auth::ControlRoots::new(
            vec![],
            vec![dir.clone()],
        ));
        let path = dir.join("m.pdf");
        let (tx, rx) = mpsc::channel();
        let req = ControlRequest::new(
            "build.templates",
            json!({ "path": path.to_string_lossy() }),
            tx,
        );
        assert!(
            handle(&mut app, &ctx, &req).is_none(),
            "answered by a worker"
        );
        let inspect = call(&mut app, &ctx, "ui.inspect", json!({}));
        assert_eq!(inspect["ok"], true, "{inspect}");
        let r = rx.recv_timeout(Duration::from_secs(60)).expect("a reply");
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["model_changed"], false, "{r}");
        assert!(r["result"]["revision"].is_u64(), "{r}");
        assert!(std::fs::read(&path).unwrap().starts_with(b"%PDF-"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What the window can check, it refuses at once, without a worker.
    #[test]
    fn a_builder_request_is_refused_at_once() {
        let (mut app, ctx) = demo();
        let (tx, _rx) = mpsc::channel();
        let req = ControlRequest::new("build.templates", json!({ "path": "x.png" }), tx);
        let r = handle(&mut app, &ctx, &req).expect("answered at once");
        assert_eq!(r["ok"], false, "{r}");
        let (tx, _rx) = mpsc::channel();
        let req = ControlRequest::new("build.templates", json!({ "stations": 1 }), tx);
        assert!(handle(&mut app, &ctx, &req).is_some());
    }

    /// A reply computed on an older model says so.
    #[test]
    fn a_reply_says_when_the_model_changed_while_it_was_computed() {
        let watch = Arc::new(AtomicU64::new(5));
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let (tx, rx) = mpsc::channel();
        reply_later(tx, 5, watch.clone(), move || {
            gate_rx.recv().unwrap();
            Ok(json!({ "answer": 42 }))
        });
        watch.store(6, Ordering::SeqCst);
        gate_tx.send(()).unwrap();
        let r = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["answer"], 42);
        assert_eq!(r["result"]["revision"], 5);
        assert_eq!(r["result"]["model_changed"], true);

        let (tx, rx) = mpsc::channel();
        reply_later(tx, 6, watch.clone(), || Err("no".into()));
        let r = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(
            (r["ok"].clone(), r["error"].clone()),
            (json!(false), json!("no"))
        );
        let (tx, rx) = mpsc::channel();
        reply_later(tx, 6, watch, || panic!("boom"));
        let r = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(r["error"].as_str().unwrap().contains("boom"), "{r}");
    }

    /// The window's revision watch follows every edit.
    #[test]
    fn the_revision_watch_follows_edits() {
        let (mut app, ctx) = demo();
        let watch = app.revision_watch();
        let before = watch.load(Ordering::SeqCst);
        let r = call(&mut app, &ctx, "model.transform", json!({ "mirror": "x" }));
        assert_eq!(r["ok"], true, "{r}");
        assert!(watch.load(Ordering::SeqCst) > before);
    }

    #[test]
    fn builder_requests_wait_longer_for_their_reply() {
        assert_eq!(reply_timeout("build.templates"), Duration::from_secs(300));
        assert_eq!(reply_timeout("build.panels"), Duration::from_secs(300));
        assert_eq!(reply_timeout("ui.inspect"), REPLY_TIMEOUT);
    }

    /// The demo with the example loading condition, named `Design`, in its project.
    fn demo_with_condition() -> (App, egui::Context) {
        let (mut app, ctx) = demo();
        let text = std::fs::read_to_string(format!(
            "{}/../../examples/demo-loadcase.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        let mut cond: seacraft_core::loading::LoadingCondition =
            serde_json::from_str(&text).unwrap();
        cond.name = "Design".into();
        cond.items.clear();
        app.set_project(seacraft_core::project::Project {
            loading_conditions: vec![cond],
            ..Default::default()
        });
        (app, ctx)
    }

    /// `build.materials`, then the request `loading.put_item` gets from it.
    fn estimate_and_item(app: &mut App, ctx: &egui::Context, name: &str) -> Value {
        let r = call(app, ctx, "build.materials", json!({}));
        assert_eq!(r["ok"], true, "{r}");
        let v = &r["result"];
        json!({
            "condition": "Design",
            "item": {
                "name": name,
                "mass_t": v["total"]["mass_t"],
                "x": v["total"]["centre"][0],
                "y": v["total"]["centre"][1],
                "z": v["total"]["centre"][2],
            },
            "revision": v["revision"],
            "schedule": v["schedule"],
        })
    }

    /// A schedule of the test's own: fillets only, so no resin ratio is needed.
    fn fillet_schedule(radius_mm: f64) -> seacraft_core::materials::Materials {
        seacraft_core::materials::Materials {
            seams: seacraft_core::materials::Seams {
                tape: None,
                fillet: Some(seacraft_core::materials::Fillet {
                    radius_mm,
                    density_kg_m3: 1.0,
                }),
            },
            ..Default::default()
        }
    }

    /// `project.set` with the project's schedule replaced by `schedule`.
    fn set_schedule(
        app: &mut App,
        ctx: &egui::Context,
        schedule: Option<seacraft_core::materials::Materials>,
    ) {
        let mut project = app.project().clone();
        project.materials = schedule;
        let r = call(app, ctx, "project.set", json!({ "project": project }));
        assert_eq!(r["ok"], true, "{r}");
    }

    #[test]
    fn build_materials_echoes_the_schedule_it_measured() {
        let (mut app, ctx) = demo_with_condition();
        let r = call(&mut app, &ctx, "build.materials", json!({}));
        assert_eq!(r["result"]["schedule"], Value::Null, "none yet: {r}");
        assert_eq!(r["result"]["schedule_changed"], false, "{r}");
        set_schedule(&mut app, &ctx, Some(fillet_schedule(10.0)));
        let r = call(&mut app, &ctx, "build.materials", json!({}));
        assert_eq!(
            r["result"]["schedule"],
            serde_json::to_value(fillet_schedule(10.0)).unwrap(),
            "{r}"
        );
        assert_eq!(r["result"]["schedule_changed"], false, "{r}");
    }

    #[test]
    fn put_item_refuses_an_item_from_a_changed_schedule() {
        let (mut app, ctx) = demo_with_condition();
        set_schedule(&mut app, &ctx, Some(fillet_schedule(10.0)));
        let req = estimate_and_item(&mut app, &ctx, "Hull shell");
        set_schedule(&mut app, &ctx, Some(fillet_schedule(20.0)));
        let undo_len = app.undo_len();
        let r = call(&mut app, &ctx, "loading.put_item", req.clone());
        assert_eq!(r["ok"], false, "{r}");
        assert_eq!(
            r["error"],
            "the materials schedule changed since the estimate"
        );
        set_schedule(&mut app, &ctx, None);
        let r = call(&mut app, &ctx, "loading.put_item", req);
        assert_eq!(r["ok"], false, "a schedule removed is a change too: {r}");
        assert!(items(&app).is_empty());
        assert_eq!(app.undo_len(), undo_len, "a refusal records nothing");

        // The same schedule again, or no `schedule` given at all, goes in.
        set_schedule(&mut app, &ctx, Some(fillet_schedule(20.0)));
        let req = estimate_and_item(&mut app, &ctx, "Hull shell");
        assert_eq!(
            call(&mut app, &ctx, "loading.put_item", req.clone())["ok"],
            true
        );
        let mut without = req;
        without.as_object_mut().unwrap().remove("schedule");
        assert_eq!(
            call(&mut app, &ctx, "loading.put_item", without)["ok"],
            true
        );
        assert_eq!(items(&app).len(), 1);
    }

    #[test]
    fn put_item_refuses_a_schedule_that_is_not_one() {
        let (mut app, ctx) = demo_with_condition();
        let mut req = estimate_and_item(&mut app, &ctx, "Hull shell");
        req["schedule"] = json!({ "layers": 3 });
        let r = call(&mut app, &ctx, "loading.put_item", req);
        assert!(r["error"].as_str().unwrap().contains("`schedule`"), "{r}");
        assert!(items(&app).is_empty());
    }

    /// The watch a `build.materials` worker checks moves with the schedule, not with other
    /// project edits.
    #[test]
    fn the_schedule_watch_follows_schedule_edits_only() {
        let (mut app, ctx) = demo_with_condition();
        let watch = app.schedule_watch();
        let before = watch.load(Ordering::SeqCst);
        let req = estimate_and_item(&mut app, &ctx, "Hull shell");
        assert_eq!(call(&mut app, &ctx, "loading.put_item", req)["ok"], true);
        assert_eq!(
            watch.load(Ordering::SeqCst),
            before,
            "an item is not the schedule"
        );
        set_schedule(&mut app, &ctx, Some(fillet_schedule(10.0)));
        assert!(watch.load(Ordering::SeqCst) > before);
    }

    /// A schedule a rounding step away through JSON is the same one; a real change is not.
    #[test]
    fn same_schedule_allows_a_json_rounding_step_only() {
        let s = |r: f64| Some(fillet_schedule(r));
        assert!(same_schedule(&None, &None));
        assert!(same_schedule(
            &s(10.0),
            &s(f64::from_bits(10.0f64.to_bits() + 1))
        ));
        assert!(!same_schedule(&s(10.0), &s(10.001)));
        assert!(!same_schedule(&s(10.0), &None));
        assert!(!same_schedule(&Some(Default::default()), &None));
    }

    /// A worker's estimate says when the schedule changed while it was measured.
    #[test]
    fn a_materials_reply_says_when_the_schedule_changed_meanwhile() {
        let watch = Arc::new(AtomicU64::new(3));
        let mut v = json!({});
        mark_schedule_change(&mut v, 3, &watch);
        assert_eq!(v["schedule_changed"], false);
        watch.store(4, Ordering::SeqCst);
        mark_schedule_change(&mut v, 3, &watch);
        assert_eq!(v["schedule_changed"], true);
    }

    fn items(app: &App) -> Vec<seacraft_core::loading::WeightItem> {
        app.project().loading_conditions[0].items.clone()
    }

    #[test]
    fn build_materials_answers_from_a_worker() {
        assert_eq!(reply_timeout("build.materials"), WORKER_TIMEOUT);
        let (mut app, ctx) = demo();
        let (tx, rx) = mpsc::channel();
        let req = ControlRequest::new("build.materials", json!({ "mode": "cc" }), tx);
        assert!(
            handle(&mut app, &ctx, &req).is_none(),
            "answered by a worker"
        );
        let r = rx.recv_timeout(Duration::from_secs(60)).expect("a reply");
        assert_eq!(r["ok"], true, "{r}");
        let v = &r["result"];
        assert_eq!(v["layers"].as_array().unwrap().len(), 3, "the demo: {v}");
        assert_eq!(v["has_glass"], false, "no schedule: {v}");
        assert!(v["total"]["mass_t"].as_f64().unwrap() > 0.0, "{v}");
        assert_eq!(v["revision"], app.revision());
        assert_eq!(v["model_changed"], false);
        assert_eq!(v["level"], 2);
        assert_eq!(v["mode"], "catmull-clark");
        assert!(v["note"].as_str().is_some_and(|n| !n.is_empty()), "{v}");
        assert_eq!(v["backend"], "app");
    }

    #[test]
    fn build_materials_refuses_bad_input_at_once() {
        let (mut app, ctx) = demo();
        for params in [
            json!({ "mode": "butterfly" }),
            json!({ "level": 9 }),
            json!({ "level": "two" }),
        ] {
            let (tx, _rx) = mpsc::channel();
            let req = ControlRequest::new("build.materials", params.clone(), tx);
            let r = handle(&mut app, &ctx, &req).expect("answered at once");
            assert_eq!(r["ok"], false, "{params}: {r}");
        }
        let mut project = app.project().clone();
        project.materials = Some(seacraft_core::materials::Materials {
            layers: [(
                "Bottom".to_string(),
                vec![seacraft_core::materials::Ply {
                    g_m2: 1.0,
                    side: seacraft_core::materials::Side::Outside,
                }],
            )]
            .into(),
            ..Default::default()
        });
        app.set_project(project);
        let (tx, _rx) = mpsc::channel();
        let req = ControlRequest::new("build.materials", json!({}), tx);
        let r = handle(&mut app, &ctx, &req).expect("answered at once");
        assert!(
            r["error"].as_str().unwrap().contains("schedule is invalid"),
            "no resin ratio: {r}"
        );
    }

    #[test]
    fn an_unreadable_project_gives_no_estimate_until_a_schedule_is_entered() {
        let dir =
            std::env::temp_dir().join(format!("seacraft-control-unread-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fef = dir.join("hull.fef");
        std::fs::copy(
            format!(
                "{}/../../examples/demo-hull.fef",
                env!("CARGO_MANIFEST_DIR")
            ),
            &fef,
        )
        .unwrap();
        std::fs::write(dir.join("hull.seacraft.json"), "{\"materials\": {").unwrap();
        let (mut app, ctx) = demo();
        app.open_model(&fef).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(app.project_error().is_some());
        let r = call(&mut app, &ctx, "build.materials", json!({}));
        assert_eq!(r["ok"], false, "{r}");
        assert!(
            r["error"].as_str().unwrap().contains("could not be read"),
            "{r}"
        );
        let req = json!({
            "condition": "Design",
            "item": {"name": "Hull", "mass_t": 0.1, "x": 1.0, "y": 0.0, "z": 0.2},
            "revision": app.revision(),
            "schedule": null,
        });
        let r = call(&mut app, &ctx, "loading.put_item", req.clone());
        assert!(
            r["error"].as_str().unwrap().contains("could not be read"),
            "{r}"
        );
        // A schedule entered since is the one the estimate reads.
        app.apply_materials_schedule(fillet_schedule(10.0));
        assert!(app.project_error().is_some(), "still not saved over");
        let r = call(&mut app, &ctx, "build.materials", json!({}));
        assert_eq!(r["ok"], true, "{r}");
        // Cleared again, it is the user's empty schedule, not the unread file's.
        app.apply_materials_schedule(seacraft_core::materials::Materials::default());
        assert_eq!(app.project().materials, None);
        assert!(app.project_error().is_some(), "still not saved over");
        let r = call(&mut app, &ctx, "build.materials", json!({}));
        assert_eq!(r["ok"], true, "{r}");
        let mut req = req;
        req["revision"] = json!(app.revision());
        let r = call(&mut app, &ctx, "loading.put_item", req);
        assert!(
            !r["error"]
                .as_str()
                .unwrap_or("")
                .contains("could not be read"),
            "{r}"
        );
    }

    #[test]
    fn put_item_adds_the_estimate_to_a_condition() {
        let (mut app, ctx) = demo_with_condition();
        let req = estimate_and_item(&mut app, &ctx, "Hull shell");
        let r = call(&mut app, &ctx, "loading.put_item", req.clone());
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["condition"], "Design");
        assert_eq!(r["result"]["item"]["name"], "Hull shell");
        assert_eq!(r["result"]["dirty"], true);
        call(&mut app, &ctx, "loading.put_item", req);
        let now = items(&app);
        assert_eq!(now.len(), 1, "a second put replaces the first: {now:?}");
        assert_eq!(now[0].name, "Hull shell");
        assert!(now[0].mass_t > 0.0);
    }

    #[test]
    fn put_item_replaces_either_default_name_when_asked() {
        let (mut app, ctx) = demo_with_condition();
        let [en, tr] = seacraft_core::materials::default_item_names();
        let req = estimate_and_item(&mut app, &ctx, tr);
        assert_eq!(call(&mut app, &ctx, "loading.put_item", req)["ok"], true);
        let mut req = estimate_and_item(&mut app, &ctx, en);
        call(&mut app, &ctx, "loading.put_item", req.clone());
        assert_eq!(items(&app).len(), 2, "without the flag both stay");
        req["also_replace_defaults"] = json!(true);
        call(&mut app, &ctx, "loading.put_item", req);
        let now = items(&app);
        assert_eq!(now.len(), 1, "{now:?}");
        assert_eq!(now[0].name, en);
    }

    #[test]
    fn put_item_refuses_a_stale_revision() {
        let (mut app, ctx) = demo_with_condition();
        let req = estimate_and_item(&mut app, &ctx, "Hull shell");
        let then = req["revision"].as_u64().unwrap();
        let moved = call(
            &mut app,
            &ctx,
            "points.move",
            json!({ "points": [0], "delta": [0.0, 0.0, 0.01] }),
        );
        assert_eq!(moved["ok"], true, "{moved}");
        let now = app.revision();
        let undo_len = app.undo_len();
        let r = call(&mut app, &ctx, "loading.put_item", req);
        assert_eq!(r["ok"], false, "{r}");
        assert_eq!(
            r["error"],
            format!("the model changed since the estimate (revision {then} → {now})")
        );
        assert!(items(&app).is_empty());
        assert_eq!(app.undo_len(), undo_len, "a refusal records nothing");
    }

    #[test]
    fn put_item_refuses_bad_requests_and_changes_nothing() {
        let (mut app, ctx) = demo_with_condition();
        let good = estimate_and_item(&mut app, &ctx, "Hull shell");
        let with = |key: &str, v: Value| {
            let mut r = good.clone();
            r[key] = v;
            r
        };
        let mut no_revision = good.clone();
        no_revision.as_object_mut().unwrap().remove("revision");
        let mut negative = good.clone();
        negative["item"]["mass_t"] = json!(-1.0);
        let mut unnamed = good.clone();
        unnamed["item"]["name"] = json!("  ");
        for (req, says) in [
            (with("condition", json!("Nope")), "Design"),
            (with("condition", Value::Null), "condition"),
            (with("item", json!("heavy")), "item"),
            (no_revision, "revision"),
            (with("revision", json!(-1)), "revision"),
            (
                with("also_replace_defaults", json!("yes")),
                "also_replace_defaults",
            ),
            (negative, "mass_t"),
            (unnamed, "name"),
        ] {
            let r = call(&mut app, &ctx, "loading.put_item", req.clone());
            assert_eq!(r["ok"], false, "{req}: {r}");
            let e = r["error"].as_str().unwrap();
            assert!(e.contains(says), "{req}: {e}");
        }
        assert!(items(&app).is_empty());
        assert_eq!(app.undo_len(), 0);
    }

    #[test]
    fn put_item_is_undoable() {
        let (mut app, ctx) = demo_with_condition();
        let req = estimate_and_item(&mut app, &ctx, "Hull shell");
        assert_eq!(call(&mut app, &ctx, "loading.put_item", req)["ok"], true);
        assert_eq!(items(&app).len(), 1);
        assert_eq!(app.undo_len(), 1);
        assert_eq!(call(&mut app, &ctx, "history.undo", json!({}))["ok"], true);
        assert!(items(&app).is_empty(), "the condition has no item");
        assert_eq!(call(&mut app, &ctx, "history.redo", json!({}))["ok"], true);
        assert_eq!(items(&app).len(), 1);
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "seacraft-control-{name}-{}.bin",
            std::process::id()
        ))
    }

    /// The test pram (a hard-chine fixture, not an example hull) at level 2, its side bowed
    /// out by `bow_m`; `name` keeps each test's file its own.
    fn pram(name: &str, bow_m: f64) -> (App, egui::Context) {
        let dir =
            std::env::temp_dir().join(format!("seacraft-control-pram-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{name}.fef"));
        let surface = seacraft_core::panels::pram_fixture(0.0, bow_m);
        std::fs::write(&path, seacraft_core::fef::write(&surface)).unwrap();
        let mut app = App::headless_for_test(Some(path.to_str().unwrap()));
        app.set_subdivision_level(2);
        (app, egui::Context::default())
    }

    /// A write root of its own for one test.
    fn root(app: &mut App, name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "seacraft-panels-root-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        app.set_control_roots(seacraft_core::control_auth::ControlRoots::new(
            vec![],
            vec![dir.clone()],
        ));
        dir
    }

    #[test]
    fn build_panels_writes_inside_the_write_root_only() {
        let (mut app, ctx) = pram("writes", 0.0);
        let dir = root(&mut app, "writes");
        let inside = dir.join("p.pdf");
        let r = call(
            &mut app,
            &ctx,
            "build.panels",
            json!({ "path": inside.to_string_lossy() }),
        );
        assert_eq!(r["ok"], true, "{r}");
        let v = &r["result"];
        assert_eq!(v["written"], true, "{v}");
        assert_eq!(v["format"], "pdf");
        assert_eq!(v["panels"].as_array().unwrap().len(), 2, "{v}");
        assert!(v["offsets_pages"].as_u64().unwrap() >= 1, "{v}");
        assert!(v["pages"].as_u64().unwrap() > v["offsets_pages"].as_u64().unwrap());
        assert_eq!(v["all_lie_flat"], true);
        assert_eq!(v["model_changed"], false);
        assert!(std::fs::read(&inside).unwrap().starts_with(b"%PDF-"));
        let r = call(
            &mut app,
            &ctx,
            "build.panels",
            json!({ "path": inside.to_string_lossy(), "offsets_pages": false }),
        );
        assert_eq!(r["result"]["offsets_pages"], 0, "{r}");

        let outside = dir.join("../seacraft-panels-outside.pdf");
        let panels = call(
            &mut app,
            &ctx,
            "build.panels",
            json!({ "path": outside.to_string_lossy() }),
        );
        let export = call(
            &mut app,
            &ctx,
            "model.export",
            json!({ "path": outside.to_string_lossy(), "format": "offsets_pdf" }),
        );
        assert_eq!(panels["ok"], false, "{panels}");
        assert_eq!(panels["error"], export["error"]);
        assert!(!outside.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_panels_without_path_measures_only() {
        let (mut app, ctx) = pram("measures", 0.0);
        let dir = root(&mut app, "measures");
        let r = call(&mut app, &ctx, "build.panels", json!({}));
        assert_eq!(r["ok"], true, "{r}");
        let v = &r["result"];
        for key in [
            "panels",
            "refused",
            "mismatches",
            "total_sheets",
            "plywood",
            "all_lie_flat",
        ] {
            assert!(v.get(key).is_some(), "{key}: {v}");
        }
        assert!(v.get("written").is_none() && v.get("path").is_none(), "{v}");
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            0,
            "nothing written"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_panels_refuses_bad_choices_at_once_with_their_names() {
        let (mut app, ctx) = pram("refuses", 0.0);
        let at_once = |app: &mut App, params: Value| {
            let (tx, _rx) = mpsc::channel();
            handle(app, &ctx, &ControlRequest::new("build.panels", params, tx))
                .expect("answered at once")
        };
        let r = at_once(&mut app, json!({ "stock_mm": "2440" }));
        assert_eq!(
            r["error"],
            "`stock_mm` takes LENGTHxWIDTH in millimetres, such as 2440x1220, not `2440`"
        );
        let r = at_once(&mut app, json!({ "max_stretch_pct": 0 }));
        assert_eq!(
            r["error"],
            "`max_stretch_pct` must be more than zero, not 0"
        );
        let r = at_once(
            &mut app,
            json!({ "path": "p.svg", "paper": "a3", "single_page": true }),
        );
        assert_eq!(
            r["error"],
            "paper, single_page apply to PDF only: an SVG or a DXF is one drawing at the scale asked for"
        );
        // The PDF-only refusal comes before the page is checked: a margin too wide for the
        // paper is no reason to refuse an SVG.
        let r = at_once(&mut app, json!({ "path": "p.svg", "margin_mm": 95 }));
        assert_eq!(
            r["error"],
            "margin_mm apply to PDF only: an SVG or a DXF is one drawing at the scale asked for"
        );
        let r = at_once(&mut app, json!({ "margin_mm": 95 }));
        let err = r["error"].as_str().expect("refused");
        assert!(err.contains("95 mm margins"), "{err}");
        assert!(
            !err.starts_with("`paper`"),
            "a margin is not the paper: {err}"
        );
        let r = at_once(&mut app, json!({ "stations": 5, "spacing": 0.3 }));
        assert_eq!(r["ok"], false, "{r}");
        let r = at_once(&mut app, json!({ "layers": "Bottom" }));
        assert_eq!(r["error"], "`layers` must be an array of layer names");
    }

    #[test]
    fn build_panels_does_not_write_a_panel_that_does_not_lie_flat() {
        let (mut app, ctx) = pram("bowed", 0.08);
        let dir = root(&mut app, "bowed");
        let path = dir.join("bowed.pdf");
        let params = json!({ "path": path.to_string_lossy(), "max_stretch_pct": 0.0001 });
        let r = call(&mut app, &ctx, "build.panels", params.clone());
        assert_eq!(r["ok"], true, "{r}");
        let v = &r["result"];
        assert_eq!(v["written"], false, "{v}");
        assert!(v["reason"].as_str().unwrap().contains("Side"), "{v}");
        assert_eq!(v["panels"].as_array().unwrap().len(), 2);
        assert!(!path.exists());
        let mut allowed = params;
        allowed["allow_undevelopable"] = json!(true);
        let r = call(&mut app, &ctx, "build.panels", allowed);
        assert_eq!(r["result"]["written"], true, "{r}");
        assert!(path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_panels_nests_inside_the_write_root_only() {
        let skiff_dir =
            std::env::temp_dir().join(format!("seacraft-control-skiff-{}", std::process::id()));
        std::fs::create_dir_all(&skiff_dir).unwrap();
        let skiff_path = skiff_dir.join("skiff.fef");
        let (skiff, _) = seacraft_core::examples::build(seacraft_core::examples::Example::Skiff4m)
            .expect("skiff");
        std::fs::write(&skiff_path, seacraft_core::fef::write(&skiff)).unwrap();
        let mut app = App::headless_for_test(Some(skiff_path.to_str().unwrap()));
        app.set_subdivision_level(3);
        let ctx = egui::Context::default();

        let dir = root(&mut app, "panels-nest");
        let canon_dir = dir.canonicalize().unwrap();
        let inside = dir.join("skiff.svg");
        let r = call(
            &mut app,
            &ctx,
            "build.panels",
            json!({ "path": inside.to_string_lossy(), "nest": "split", "gap_mm": 10 }),
        );
        assert_eq!(r["ok"], true, "{r}");
        let v = &r["result"];
        assert_eq!(v["written"], true, "{v}");
        assert_eq!(v["layout"]["mode"], "split", "{v}");
        let sheets = v["layout"]["sheets"].as_array().unwrap().len();
        assert!(sheets >= 1, "{v}");
        let files = v["sheet_files"].as_array().expect("sheet_files");
        assert_eq!(files.len(), sheets, "{v}");
        assert!(std::fs::read_to_string(&inside).unwrap().contains("<svg"));
        for f in files {
            let p = std::path::PathBuf::from(f.as_str().expect("string path"));
            assert!(
                p.canonicalize().unwrap().starts_with(&canon_dir),
                "{} escaped {}",
                p.display(),
                canon_dir.display()
            );
            assert!(std::fs::read_to_string(&p).unwrap().contains("<svg"));
        }
        assert_eq!(v["stale_sheet_files"], json!([]), "{v}");

        // A sheet file beyond this layout is named in the reply and left untouched.
        let extra = seacraft_core::panels::sheet_file_name(&inside, sheets);
        std::fs::write(&extra, "hand edited").unwrap();
        let r = call(
            &mut app,
            &ctx,
            "build.panels",
            json!({ "path": inside.to_string_lossy(), "nest": "split", "gap_mm": 10 }),
        );
        let v = &r["result"];
        // Compared canonical: the reply names the file under the canonical write root, which is
        // `/private/var/…` on macOS and `\\?\C:\…` with long names on Windows.
        let stale: Vec<std::path::PathBuf> = v["stale_sheet_files"]
            .as_array()
            .expect("stale_sheet_files")
            .iter()
            .map(|f| {
                std::path::PathBuf::from(f.as_str().expect("string path"))
                    .canonicalize()
                    .unwrap()
            })
            .collect();
        assert_eq!(stale, vec![extra.canonicalize().unwrap()], "{v}");
        assert!(
            v["warnings"][0]
                .as_str()
                .unwrap_or_default()
                .contains("1 older sheet file"),
            "{v}"
        );
        assert_eq!(std::fs::read_to_string(&extra).unwrap(), "hand edited");
        std::fs::remove_file(&extra).unwrap();

        let outside = dir.join("../seacraft-panels-nest-outside.svg");
        let _ = std::fs::remove_file(&outside);
        let _ = std::fs::remove_file(seacraft_core::panels::sheet_file_name(&outside, 0));
        let r = call(
            &mut app,
            &ctx,
            "build.panels",
            json!({ "path": outside.to_string_lossy(), "nest": "split" }),
        );
        assert_eq!(r["ok"], false, "{r}");
        assert!(!outside.exists());
        assert!(!seacraft_core::panels::sheet_file_name(&outside, 0).exists());

        #[cfg(unix)]
        {
            std::fs::write(&outside, "keep").unwrap();
            std::os::unix::fs::symlink(&outside, dir.join("trap-sheet-1.svg")).unwrap();
            let trap = dir.join("trap.svg");
            let r = call(
                &mut app,
                &ctx,
                "build.panels",
                json!({ "path": trap.to_string_lossy(), "nest": "split" }),
            );
            assert_eq!(r["ok"], false, "{r}");
            assert!(
                r["error"].as_str().unwrap_or("").contains("write-root"),
                "{r}"
            );
            assert!(!trap.exists());
            assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");
            let _ = std::fs::remove_file(&outside);
        }

        let (tx, _rx) = mpsc::channel();
        let bad_gap = handle(
            &mut app,
            &ctx,
            &ControlRequest::new("build.panels", json!({ "nest": "split", "gap_mm": 0 }), tx),
        )
        .expect("answered at once");
        assert_eq!(bad_gap["ok"], false, "{bad_gap}");
        assert!(
            bad_gap["error"].as_str().unwrap().contains("`gap_mm`"),
            "{bad_gap}"
        );

        let (tx, _rx) = mpsc::channel();
        let bad_nest = handle(
            &mut app,
            &ctx,
            &ControlRequest::new("build.panels", json!({ "nest": "tetris" }), tx),
        )
        .expect("answered at once");
        assert_eq!(bad_nest["ok"], false, "{bad_nest}");
        assert!(
            bad_nest["error"].as_str().unwrap().contains("`nest`"),
            "{bad_nest}"
        );

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&skiff_dir);
    }

    #[test]
    fn ui_set_opens_builder_panels() {
        let (mut app, ctx) = pram("ui_set", 0.0);
        let r = call(&mut app, &ctx, "ui.set", json!({ "panels": true }));
        assert_eq!(r["ok"], true, "{r}");
        assert!(app.show_panels());
    }

    #[test]
    fn build_templates_writes_inside_the_write_root_only() {
        let (mut app, ctx) = demo();
        let dir =
            std::env::temp_dir().join(format!("seacraft-templates-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        app.set_control_roots(seacraft_core::control_auth::ControlRoots::new(
            vec![],
            vec![dir.clone()],
        ));
        let inside = dir.join("m.pdf");
        let r = call(
            &mut app,
            &ctx,
            "build.templates",
            json!({ "path": inside.to_string_lossy(), "skin_mm": 6 }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert!(r["result"]["pages"].as_u64().unwrap() > 0, "{r}");
        assert_eq!(r["result"]["sheets"].as_array().unwrap().len(), 11, "{r}");
        assert_eq!(r["result"]["format"], "pdf");
        assert!(std::fs::read(&inside).unwrap().starts_with(b"%PDF-"));
        let dxf = dir.join("m.dxf");
        let r = call(
            &mut app,
            &ctx,
            "build.templates",
            json!({ "path": dxf.to_string_lossy(), "profile": true }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["pages"], Value::Null);
        assert_eq!(r["result"]["sheets"].as_array().unwrap().len(), 12, "{r}");

        let outside = dir.join("../seacraft-templates-outside.pdf");
        let templates = call(
            &mut app,
            &ctx,
            "build.templates",
            json!({ "path": outside.to_string_lossy() }),
        );
        let export = call(
            &mut app,
            &ctx,
            "model.export",
            json!({ "path": outside.to_string_lossy(), "format": "offsets_pdf" }),
        );
        assert_eq!(templates["ok"], false, "{templates}");
        assert_eq!(templates["error"], export["error"]);
        assert!(!outside.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_templates_refuses_two_station_choices_and_bad_values() {
        let (mut app, ctx) = demo();
        let path = scratch("bad-templates.pdf");
        let path = path.to_string_lossy();
        for (params, key) in [
            (json!({ "stations": 5, "spacing": 0.5 }), "spacing"),
            (json!({ "spacing": 0.5, "at": [1.0] }), "at"),
            (json!({ "skin_mm": -1 }), "skin_mm"),
            (json!({ "scale": "1:0" }), "scale"),
            (json!({ "paper": "a5" }), "paper"),
            (json!({ "transom_x": 1.0 }), "transom_rake_deg"),
            (json!({ "stations": 1 }), "stations"),
        ] {
            let mut params = params;
            params["path"] = json!(path);
            let r = call(&mut app, &ctx, "build.templates", params.clone());
            assert_eq!(r["ok"], false, "{params}: {r}");
            let err = r["error"].as_str().unwrap();
            assert!(err.contains(key), "{params}: {err}");
        }
        assert!(!std::path::Path::new(path.as_ref()).exists());
    }

    #[test]
    fn ui_set_waves_opens_the_view() {
        use crate::analysis_views::AnalysisView;
        let (mut app, ctx) = demo();
        assert_eq!(app.analysis_view(), None);
        let r = call(&mut app, &ctx, "ui.set", json!({ "waves": true }));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(app.analysis_view(), Some(AnalysisView::Waves));
        assert!(!app.wave_settings().plan_contours);
        let r = call(&mut app, &ctx, "ui.set", json!({ "waves": 1 }));
        assert_eq!(r["ok"], false, "{r}");
        assert!(
            r["error"]
                .as_str()
                .unwrap()
                .contains("`waves` must be true or false"),
            "{r}"
        );
        assert_eq!(
            app.analysis_view(),
            Some(AnalysisView::Waves),
            "a bad value changes nothing"
        );
        let r = call(&mut app, &ctx, "ui.set", json!({ "waves": false }));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(app.analysis_view(), None);
        // `false` closes only the wave view, not another one.
        app.open_analysis_view(AnalysisView::Offsets);
        call(&mut app, &ctx, "ui.set", json!({ "waves": false }));
        assert_eq!(app.analysis_view(), Some(AnalysisView::Offsets));
    }

    #[test]
    fn ui_set_opens_the_templates_window() {
        let (mut app, ctx) = demo();
        let r = call(&mut app, &ctx, "ui.set", json!({ "templates": true }));
        assert_eq!(r["ok"], true, "{r}");
        assert!(app.show_templates());
    }

    #[test]
    fn model_export_writes_the_offsets_pdf() {
        let (mut app, ctx) = demo();
        let metric = scratch("offsets.pdf");
        let r = call(
            &mut app,
            &ctx,
            "model.export",
            json!({ "path": metric.to_string_lossy(), "format": "offsets_pdf" }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert!(r["result"]["bytes"].as_u64().unwrap() > 0, "{r}");
        let bytes = std::fs::read(&metric).unwrap();
        assert!(bytes.starts_with(b"%PDF-"));
        let both = scratch("offsets-imperial.pdf");
        let r = call(
            &mut app,
            &ctx,
            "model.export",
            json!({ "path": both.to_string_lossy(), "format": "offsets_pdf", "imperial": true }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert!(std::fs::metadata(&both).unwrap().len() > bytes.len() as u64);
        // The table's counts: 40 stations need a second page for each table.
        let r = call(
            &mut app,
            &ctx,
            "model.export",
            json!({ "path": metric.to_string_lossy(), "format": "offsets_pdf", "stations": 40, "level": 1 }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["pages"], 4, "{r}");
        assert_eq!(r["result"]["stations"], 40, "{r}");
        let r = call(
            &mut app,
            &ctx,
            "model.export",
            json!({ "path": metric.to_string_lossy(), "format": "offsets_pdf", "combs": true }),
        );
        assert_eq!(r["ok"], false, "{r}");
        let r = call(
            &mut app,
            &ctx,
            "model.export",
            json!({ "path": metric.to_string_lossy(), "format": "svg", "imperial": true }),
        );
        assert_eq!(r["ok"], false, "{r}");
        assert!(r["error"].as_str().unwrap().contains("imperial"), "{r}");
        let _ = std::fs::remove_file(metric);
        let _ = std::fs::remove_file(both);
    }

    /// C05: `model.export` draws a linesplan with the section options it is
    /// given (what connected-mode `export_linesplan` forwards); an omitted
    /// option keeps the viewports' setting, and the viewports are untouched.
    #[test]
    fn model_export_draws_the_linesplan_with_the_options_it_is_given() {
        use seacraft_core::linesplan;
        let (mut app, ctx) = demo();
        let surface = app.surface().unwrap().clone();
        let viewport = app
            .display()
            .section_options(app.subdivision_level(), app.subdivision_mode());
        let svg_path = scratch("lines.svg");
        let svg_text = svg_path.to_string_lossy().to_string();

        // An old call: the viewports' options, as the File menu writes.
        let r = call(
            &mut app,
            &ctx,
            "model.export",
            json!({ "path": svg_text, "format": "svg" }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["stations"], viewport.stations);
        assert_eq!(
            std::fs::read_to_string(&svg_path).unwrap(),
            linesplan::svg(&surface, viewport)
        );

        // Explicit options win, one by one.
        let asked = linesplan::LinesplanOptions {
            stations: 5,
            buttocks: 3,
            waterlines: 4,
            level: 1,
            combs: !viewport.combs,
            comb_scale: 1.5,
            ..viewport
        };
        assert_ne!(asked.stations, viewport.stations);
        let r = call(
            &mut app,
            &ctx,
            "model.export",
            json!({
                "path": svg_text, "format": "svg", "stations": 5, "buttocks": 3,
                "waterlines": 4, "level": 1, "combs": asked.combs, "comb_scale": 1.5,
            }),
        );
        assert_eq!(r["ok"], true, "{r}");
        for (key, value) in [
            ("stations", json!(5)),
            ("buttocks", json!(3)),
            ("waterlines", json!(4)),
            ("level", json!(1)),
            ("combs", json!(asked.combs)),
            ("comb_scale", json!(1.5)),
        ] {
            assert_eq!(r["result"][key], value, "{key}: {r}");
        }
        assert_eq!(
            std::fs::read_to_string(&svg_path).unwrap(),
            linesplan::svg(&surface, asked)
        );
        // Only `stations`: the rest stays the viewports'.
        let dxf_path = scratch("lines.dxf");
        let dxf_text = dxf_path.to_string_lossy().to_string();
        let r = call(
            &mut app,
            &ctx,
            "model.export",
            json!({ "path": dxf_text, "format": "dxf", "stations": 7 }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(
            std::fs::read_to_string(&dxf_path).unwrap(),
            linesplan::dxf(
                &surface,
                linesplan::LinesplanOptions {
                    stations: 7,
                    ..viewport
                }
            )
        );
        // The viewports kept their own counts.
        assert_eq!(app.display().stations, viewport.stations);
        assert_eq!(app.display().combs, viewport.combs);

        // Section options are refused for a mesh, and out of range.
        let obj_text = scratch("lines.obj").to_string_lossy().to_string();
        let r = call(
            &mut app,
            &ctx,
            "model.export",
            json!({ "path": obj_text, "format": "obj", "stations": 5 }),
        );
        assert_eq!(r["ok"], false, "{r}");
        assert!(r["error"].as_str().unwrap().contains("linesplan"), "{r}");
        for bad in [
            json!({ "stations": 0 }),
            json!({ "stations": 2.5 }),
            json!({ "waterlines": -1 }),
            json!({ "combs": "yes" }),
            json!({ "comb_scale": "big" }),
            json!({ "level": 9 }),
        ] {
            let mut params = json!({ "path": svg_text, "format": "svg" });
            for (k, v) in bad.as_object().unwrap() {
                params[k] = v.clone();
            }
            let r = call(&mut app, &ctx, "model.export", params);
            assert_eq!(r["ok"], false, "{bad}: {r}");
        }
        let _ = std::fs::remove_file(&svg_path);
        let _ = std::fs::remove_file(&dxf_path);
    }

    #[test]
    fn project_get_and_set_over_control() {
        let (mut app, ctx) = demo();
        let r = call(&mut app, &ctx, "project.get", json!({}));
        assert_eq!(r["result"]["format"], "seacraft-project", "{r}");
        let windage = json!([{ "name": "Deckhouse", "area_m2": 3.5, "z_centroid": 2.4 }]);
        let project = json!({ "format": "seacraft-project", "version": 1, "windage": windage });
        let r = call(&mut app, &ctx, "project.set", json!({ "project": project }));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["empty"], false);
        let r = call(&mut app, &ctx, "project.get", json!({}));
        assert_eq!(r["result"]["windage"], windage);
        // A bare loading condition is not a project, and nothing changes.
        let r = call(
            &mut app,
            &ctx,
            "project.set",
            json!({ "project": { "name": "x" } }),
        );
        assert_eq!(r["ok"], false, "{r}");
        assert_eq!(app.project().windage.len(), 1);
    }

    #[test]
    fn loading_compute_over_control() {
        let (mut app, ctx) = demo();
        let cond_text = std::fs::read_to_string(format!(
            "{}/../../examples/demo-loadcase.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        let cond: seacraft_core::loading::LoadingCondition =
            serde_json::from_str(&cond_text).unwrap();
        let project = seacraft_core::project::Project {
            loading_conditions: vec![cond],
            ..Default::default()
        };
        app.set_project(project);

        let r = call(&mut app, &ctx, "loading.compute", json!({}));
        assert_eq!(r["ok"], true, "{r}");
        let disp = r["result"]["displacement_t"]
            .as_f64()
            .expect("displacement");
        assert!((disp - 12.147).abs() < 0.05, "disp {disp}");
        let draft = r["result"]["draft"].as_f64().expect("draft");
        assert!((draft - 0.620).abs() < 0.01, "draft {draft}");
    }

    #[test]
    fn damage_compute_over_control() {
        let (mut app, ctx) = demo();
        let dc_text = std::fs::read_to_string(format!(
            "{}/../../examples/demo-damage.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        let dc: seacraft_core::damage::DamageCase = serde_json::from_str(&dc_text).unwrap();
        let project = seacraft_core::project::Project {
            damage_cases: vec![dc],
            ..Default::default()
        };
        app.set_project(project);

        let r = call(&mut app, &ctx, "damage.compute", json!({}));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["equilibrium_found"], true);
        let draft = r["result"]["draft"].as_f64().expect("draft");
        assert!(draft > 0.60, "draft {draft}");
    }

    #[test]
    fn inspect_set_move_hydro_and_render_over_control() {
        let (mut app, ctx) = demo();

        // ---- inspect on the freshly loaded demo ------------------------
        let r = call(&mut app, &ctx, "ui.inspect", json!({}));
        assert_eq!(r["ok"], true, "{r}");
        let v = &r["result"];
        assert_eq!(v["version"], seacraft_core::VERSION);
        assert_eq!(v["dirty"], true, "a built-in demo is unsaved work: {v}");
        assert_eq!(v["level"], 2);
        assert_eq!(v["mode"], "loop");
        assert_eq!(v["active_view"], 0);
        assert_eq!(v["undo_len"], 0);
        assert!(v["points"].as_u64().unwrap() > 10, "{v}");
        assert!(v["faces"].as_u64().unwrap() > 5, "{v}");
        assert_eq!(v["layers"], 3, "the demo: bottom, topsides, transom");
        assert_eq!(v["active_layer"], 0);
        assert_eq!(v["picked_face"], Value::Null);
        assert_eq!(v["selected_point"], Value::Null);
        assert_eq!(v["display"]["shaded"], true);
        assert_eq!(v["display"]["analysis"], "shaded");
        assert_eq!(v["hydro"]["draft"], 0.62);
        assert_eq!(v["hydro"]["kg"], 2.2);
        assert_eq!(v["hydro"]["free_trim"], false);
        assert!(v["hydro"]["result"].is_null(), "nothing measured yet: {v}");

        // ---- ui.set changes display and model settings ------------------
        let r = call(
            &mut app,
            &ctx,
            "ui.set",
            json!({ "shaded": false, "analysis": "zebra", "level": 1, "active_view": 2 }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["display"]["shaded"], false);
        assert_eq!(r["result"]["display"]["analysis"], "zebra");
        assert_eq!(r["result"]["level"], 1);
        assert_eq!(r["result"]["active_view"], 2);
        assert_eq!(
            app.display().analysis,
            AnalysisMode::Zebra { stripes: 14.0 }
        );
        for bad in [
            json!({ "nope": 1 }),
            json!({ "level": 9 }),
            json!({ "level": 1.5 }),
            json!({ "level": "high" }),
            json!({ "active_view": -1 }),
            json!({ "analysis": "hologram" }),
            json!({ "shaded": "yes" }),
            // A batch with one bad key applies nothing at all.
            json!({ "shaded": true, "waterplane": "maybe" }),
        ] {
            let r = call(&mut app, &ctx, "ui.set", bad.clone());
            assert_eq!(r["ok"], false, "{bad}: {r}");
        }
        assert!(!app.display().shaded, "a refused batch changed nothing");
        assert!(app.display().waterplane);

        // ---- ui.view and ui.camera -------------------------------------
        let r = call(&mut app, &ctx, "ui.view", json!({ "view": "body" }));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(app.active_view(), 3);
        assert_eq!(r["result"]["camera"]["kind"], "Body plan");
        assert_eq!(
            call(&mut app, &ctx, "ui.view", json!({ "view": "fit" }))["ok"],
            true
        );
        assert_eq!(
            call(&mut app, &ctx, "ui.view", json!({ "view": "sideways" }))["ok"],
            false
        );
        assert_eq!(call(&mut app, &ctx, "ui.view", json!({}))["ok"], false);

        let r = call(
            &mut app,
            &ctx,
            "ui.camera",
            json!({ "view": 1, "yaw": 90, "pitch": 10, "ortho_height": 6.0 }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert!(
            (app.cameras()[1].yaw - std::f64::consts::FRAC_PI_2).abs() < 1e-9,
            "{r}"
        );
        assert!((app.cameras()[1].pitch - 10f64.to_radians()).abs() < 1e-9);
        assert_eq!(r["result"]["ortho_height"], 6.0);
        // A perspective camera can be aimed and moved; the pitch stops short
        // of the pole where the basis degenerates.
        let r = call(
            &mut app,
            &ctx,
            "ui.camera",
            json!({ "view": 0, "yaw": -30, "pitch": 90, "distance": 40, "target": [1, 2, 3] }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert!((app.cameras()[0].target - Vec3::new(1.0, 2.0, 3.0)).length() < 1e-12);
        assert!(app.cameras()[0].pitch < std::f64::consts::FRAC_PI_2);
        for bad in [
            json!({ "distance": 0 }),
            json!({ "distance": -1 }),
            json!({ "ortho_height": 0 }),
            json!({ "distance": "far" }),
            json!({ "view": 7 }),
            json!({ "target": [1, 2] }),
            json!({ "target": [1, 2, "x"] }),
            json!({ "yaw": "left" }),
        ] {
            assert_eq!(
                call(&mut app, &ctx, "ui.camera", bad.clone())["ok"],
                false,
                "{bad}"
            );
        }

        // ---- point.move: undoable, and the next frame sees it -----------
        let before = app.surface().unwrap().points[3].p;
        let r = call(
            &mut app,
            &ctx,
            "point.move",
            json!({ "index": 3, "delta": [0.25, 0.0, 0.1] }),
        );
        assert_eq!(r["ok"], true, "{r}");
        let after = app.surface().unwrap().points[3].p;
        assert!(
            (after - before - Vec3::new(0.25, 0.0, 0.1)).length() < 1e-12,
            "{after:?} vs {before:?}"
        );
        assert_eq!(app.undo_len(), 1, "the move is undoable");
        assert_eq!(app.selected(), Some(3));
        assert_eq!(r["result"]["undo_len"], 1);
        let r = call(
            &mut app,
            &ctx,
            "point.move",
            json!({ "index": 3, "xyz": [-1.0, -2.0, 0.5] }),
        );
        assert_eq!(r["ok"], true, "{r}");
        let moved = app.surface().unwrap().points[3].p;
        assert!((moved - Vec3::new(-1.0, -2.0, 0.5)).length() < 1e-12, "{r}");
        assert_eq!(app.undo_len(), 2);
        assert_eq!(
            call(
                &mut app,
                &ctx,
                "point.move",
                json!({ "index": 99999, "xyz": [0, 0, 0] })
            )["ok"],
            false
        );
        assert_eq!(
            call(
                &mut app,
                &ctx,
                "point.move",
                json!({ "index": -3, "xyz": [0, 0, 0] })
            )["ok"],
            false
        );
        assert_eq!(
            call(&mut app, &ctx, "point.move", json!({ "index": 3 }))["ok"],
            false,
            "needs xyz or delta"
        );
        assert_eq!(
            call(
                &mut app,
                &ctx,
                "point.move",
                json!({ "index": 3, "xyz": [1, 2] })
            )["ok"],
            false
        );
        let r = call(&mut app, &ctx, "ui.inspect", json!({}));
        assert_eq!(r["result"]["selected_point"], 3);
        assert_eq!(r["result"]["undo_len"], 2);

        // ---- edge.crease -------------------------------------------------
        let edge = app.surface().unwrap().edges[0].key();
        let r = call(
            &mut app,
            &ctx,
            "edge.crease",
            json!({ "edge": [edge.0, edge.1], "crease": true }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert!(app.surface().unwrap().edges[0].crease);
        assert_eq!(
            call(&mut app, &ctx, "edge.crease", json!({ "edge": [0, 99999] }))["ok"],
            false
        );
        assert_eq!(
            call(&mut app, &ctx, "edge.crease", json!({ "edge": [0] }))["ok"],
            false
        );

        // ---- synthetic input waits for the next frame --------------------
        let r = call(&mut app, &ctx, "ui.click", json!({ "x": 700, "y": 400 }));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(app.synthetic_len(), 3, "move, press, release");
        let mut raw = egui::RawInput::default();
        app.raw_input_hook(&mut raw);
        assert_eq!(raw.events.len(), 3);
        assert_eq!(app.synthetic_len(), 0, "the queue is drained by the frame");
        assert_eq!(
            call(&mut app, &ctx, "ui.key", json!({ "key": "Escape" }))["ok"],
            true
        );
        assert_eq!(
            call(&mut app, &ctx, "ui.key", json!({ "key": "Num2" }))["ok"],
            true,
            "num aliases name the number keys"
        );
        assert_eq!(
            call(&mut app, &ctx, "ui.key", json!({ "key": "NoSuchKey" }))["ok"],
            false
        );
        assert_eq!(
            call(
                &mut app,
                &ctx,
                "ui.drag",
                json!({ "from": [10, 10], "to": [80, 60], "steps": 4 })
            )["ok"],
            true
        );
        assert_eq!(
            call(&mut app, &ctx, "ui.drag", json!({ "from": [10] }))["ok"],
            false
        );
        assert_eq!(
            call(
                &mut app,
                &ctx,
                "ui.scroll",
                json!({ "x": 700, "y": 400, "delta": -2 })
            )["ok"],
            true
        );
        assert_eq!(call(&mut app, &ctx, "ui.scroll", json!({}))["ok"], false);
        assert_eq!(
            call(&mut app, &ctx, "ui.move", json!({ "x": 5, "y": 5 }))["ok"],
            true
        );

        // ---- hydro.compute reports the measurement -----------------------
        let r = call(
            &mut app,
            &ctx,
            "hydro.compute",
            json!({ "draft": 0.5, "kg": 2.0 }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["draft"], 0.5);
        assert_eq!(r["result"]["kg"], 2.0);
        let volume = r["result"]["result"]["volume_m3"].as_f64().expect("volume");
        assert!(volume > 5.0 && volume < 30.0, "volume {volume}");
        assert_eq!(r["result"]["result"]["draft"], 0.5);
        assert_eq!(
            call(&mut app, &ctx, "hydro.compute", json!({ "draft": 1e9 }))["ok"],
            false
        );
        assert_eq!(
            call(&mut app, &ctx, "hydro.compute", json!({ "heel_deg": 400 }))["ok"],
            false
        );

        // ---- stability.cross_curves --------------------------------------
        let r = call(
            &mut app,
            &ctx,
            "stability.cross_curves",
            json!({ "kg": 2.2, "free_trim": false }),
        );
        assert_eq!(r["ok"], true, "{r}");
        let curves = r["result"]["curves"].as_array().expect("curves");
        assert_eq!(curves.len(), 9, "0..80 deg in 10 deg steps");
        assert_eq!(curves[0]["points"].as_array().unwrap().len(), 5);
        assert!(
            r["result"]["imo"].is_object(),
            "IMO criteria for the design displacement: {r}"
        );
        assert_eq!(
            call(
                &mut app,
                &ctx,
                "stability.cross_curves",
                json!({ "lcg": "forward" })
            )["ok"],
            false
        );

        // ---- curves.bonjean: read-only, and it does not dirty the model ---
        let dirty_before = app.is_dirty();
        let undo_before = app.undo_len();
        let r = call(
            &mut app,
            &ctx,
            "curves.bonjean",
            json!({ "stations": 11, "drafts": [0.3, 0.6, 1.2] }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["drafts_m"], json!([0.3, 0.6, 1.2]));
        let sections = r["result"]["sections"].as_array().expect("sections");
        assert_eq!(sections.len(), 11, "{r}");
        let area = sections[5]["areas_m2"][1].as_f64().expect("an area");
        assert!(area > 0.5 && area < 3.0, "mid station at T = 0.6: {area}");
        assert!(
            r["result"]["area_max_m2"].as_f64().unwrap_or(0.0) >= area,
            "the family maximum covers the mid station: {r}"
        );
        assert_eq!(
            app.is_dirty(),
            dirty_before,
            "a measurement must not dirty the model"
        );
        assert_eq!(
            app.undo_len(),
            undo_before,
            "a measurement must not push undo"
        );
        // The default draft range comes from the hull's own depth.
        let d = call(
            &mut app,
            &ctx,
            "curves.bonjean",
            json!({ "draft_steps": 3 }),
        );
        assert_eq!(d["ok"], true, "{d}");
        let top = d["result"]["drafts_m"][2].as_f64().unwrap_or(0.0);
        assert!(
            (top - d["result"]["depth_m"].as_f64().unwrap_or(-1.0)).abs() < 1e-9,
            "{d}"
        );
        for bad in [
            json!({ "drafts": [0.5] }),
            json!({ "drafts": [0.0, 0.5] }),
            json!({ "drafts": "0.5,1.0" }),
            json!({ "stations": 500 }),
            json!({ "level": 9 }),
        ] {
            assert_eq!(
                call(&mut app, &ctx, "curves.bonjean", bad.clone())["ok"],
                false,
                "{bad}"
            );
        }

        // ---- model.split_face / model.insert_edge: edits with undo ----------
        let faces_before = app.face_count();
        let undo_before = app.undo_len();
        let r = call(&mut app, &ctx, "model.split_face", json!({ "face": 0 }));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["pieces"], 4, "a quad fans into four: {r}");
        assert_eq!(app.face_count(), faces_before + 3, "{r}");
        assert_eq!(
            app.undo_len(),
            undo_before + 1,
            "a topology edit is undoable"
        );
        assert_eq!(r["result"]["undo_len"], json!(app.undo_len()));
        // The fan's point is a real control point and the fan edges exist.
        let new_point = r["result"]["point"].as_u64().unwrap_or(u64::MAX);
        let r = call(
            &mut app,
            &ctx,
            "edge.crease",
            json!({ "edge": [new_point, 0], "crease": true }),
        );
        assert_eq!(r["ok"], true, "{r}");
        // The edit is one snapshot, so one undo (Ctrl+Z in the window, the
        // history unit test covers the key path) takes the whole fan away.
        // `ui.key` only queues synthetic input; the frame applies it, so the
        // count is checked through the queue length here instead.
        assert!(app.undo_len() > undo_before, "no snapshot was taken");
        let r = call(
            &mut app,
            &ctx,
            "ui.key",
            json!({ "key": "Z", "ctrl": true }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert!(app.synthetic_len() >= 2, "press and release are queued");
        // insert_edge shares the same validation path as the core and CLI tests
        // (which exercise the positive case); here it is the refusals and the
        // snapshot that matter for the control channel.
        assert_eq!(
            call(
                &mut app,
                &ctx,
                "model.insert_edge",
                json!({ "face": 0, "a": 0, "b": 1 })
            )["ok"],
            false
        );
        assert_eq!(
            call(
                &mut app,
                &ctx,
                "model.insert_edge",
                json!({ "face": 0, "a": 0, "b": 100_000 })
            )["ok"],
            false
        );
        assert_eq!(
            app.face_count(),
            faces_before + 3,
            "a refused insert_edge changes nothing (the split above stands)"
        );
        assert_eq!(
            call(
                &mut app,
                &ctx,
                "model.split_face",
                json!({ "face": 10_000 })
            )["ok"],
            false
        );
        assert_eq!(
            call(&mut app, &ctx, "model.split_face", json!({}))["ok"],
            false
        );

        // ---- resistance.compute / planing.compute: read-only power ---------
        let dirty_before = app.is_dirty();
        let undo_before = app.undo_len();
        let r = call(
            &mut app,
            &ctx,
            "resistance.compute",
            json!({ "draft": 0.62, "speeds": [8.0, 12.0], "propeller_diameter": 0.45 }),
        );
        assert_eq!(r["ok"], true, "{r}");
        let pts = r["result"]["speeds"].as_array().expect("speeds");
        assert_eq!(pts.len(), 2, "{r}");
        assert!(
            (pts[0]["pe_w"].as_f64().unwrap_or(0.0)
                - pts[0]["rt_n"].as_f64().unwrap_or(0.0)
                    * pts[0]["speed_m_s"].as_f64().unwrap_or(0.0))
            .abs()
                < 1e-6
        );
        assert_eq!(
            r["result"]["propulsion"].as_array().map(Vec::len),
            Some(2),
            "{r}"
        );
        let rm = call(
            &mut app,
            &ctx,
            "resistance.compute",
            json!({ "draft": 0.62, "speeds": [8.0, 12.0], "method": "michell", "cat_spacing": 15.0 }),
        );
        assert_eq!(rm["ok"], true, "{rm}");
        assert_eq!(rm["result"]["method"], "michell");
        assert_eq!(rm["result"]["speeds"].as_array().map(Vec::len), Some(2));
        let rd = call(
            &mut app,
            &ctx,
            "resistance.compute",
            json!({ "draft": 0.62, "speeds": [6.0, 8.0], "method": "dsyhs" }),
        );
        assert_eq!(rd["ok"], true, "{rd}");
        assert_eq!(rd["result"]["method"], "dsyhs");
        assert_eq!(rd["result"]["speeds"].as_array().map(Vec::len), Some(2));
        let p = call(
            &mut app,
            &ctx,
            "planing.compute",
            json!({ "speeds": [20.0], "deadrise": 15.0 }),
        );
        assert_eq!(p["ok"], true, "{p}");
        let row = &p["result"]["speeds"][0];
        let lcp = row["lcp_over_b"].as_f64().unwrap_or(0.0);
        let lcg = p["result"]["setup"]["hull"]["lcg_from_transom_m"]
            .as_f64()
            .unwrap_or(0.0)
            / p["result"]["setup"]["hull"]["beam_m"]
                .as_f64()
                .unwrap_or(1.0);
        assert!((lcp - lcg).abs() < 1e-3, "LCP/b {lcp} against LCG/b {lcg}");
        assert_eq!(
            app.is_dirty(),
            dirty_before,
            "a measurement must not dirty the model"
        );
        assert_eq!(
            app.undo_len(),
            undo_before,
            "a measurement must not push undo"
        );
        // Unknown keys are ignored by the control channel; a bad *value* is not.
        assert_eq!(
            call(&mut app, &ctx, "planing.compute", json!({ "draft": -1.0 }))["ok"],
            false
        );
        assert_eq!(
            call(
                &mut app,
                &ctx,
                "resistance.compute",
                json!({ "draft": 0.0 })
            )["ok"],
            false
        );

        // ---- seakeeping.compute: strip-theory motions ----------------------
        let dirty_before = app.is_dirty();
        let undo_before = app.undo_len();
        let r = call(
            &mut app,
            &ctx,
            "seakeeping.compute",
            json!({ "draft": 0.62, "speed_kn": 6.0, "kg": 2.2, "points": 5, "stations": 11 }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["backend"], "app");
        let freqs = r["result"]["frequencies"]
            .as_array()
            .expect("frequencies array");
        assert_eq!(freqs.len(), 5);
        assert!(r["result"]["natural_heave_omega"].as_f64().unwrap() > 0.0);
        assert_eq!(app.is_dirty(), dirty_before);
        assert_eq!(app.undo_len(), undo_before);
        assert_eq!(
            call(
                &mut app,
                &ctx,
                "seakeeping.compute",
                json!({ "draft": -1.0 })
            )["ok"],
            false
        );

        // ---- seakeeping.irregular: sea-state responses ---------------------
        let dirty_before = app.is_dirty();
        let undo_before = app.undo_len();
        let r = call(
            &mut app,
            &ctx,
            "seakeeping.irregular",
            json!({
                "draft": 0.62, "speed_kn": 6.0, "kg": 0.392, "stations": 11,
                "hs": 1.0, "tp": 4.0, "omegas": 20,
                "points": [{"name": "Deck", "x": 0.0}]
            }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["backend"], "app");
        assert_eq!(r["result"]["points"][0]["name"], "Deck");
        assert!(r["result"]["heave"]["significant"].as_f64().unwrap() > 0.0);
        assert_eq!(app.is_dirty(), dirty_before);
        assert_eq!(app.undo_len(), undo_before);
        for bad in [
            json!({ "draft": 0.62 }),
            json!({ "draft": 0.62, "hs": 1.0, "tp": 0.0 }),
            json!({ "draft": 0.62, "hs": 1.0, "tp": 4.0, "gamma": 0.1 }),
            json!({ "draft": 0.62, "hs": 1.0, "tp": 4.0, "points": [{"x": "a"}] }),
        ] {
            assert_eq!(
                call(&mut app, &ctx, "seakeeping.irregular", bad.clone())["ok"],
                false,
                "{bad}"
            );
        }

        // ---- curves.offsets: the same table from the app's model ----------
        let dirty_before = app.is_dirty();
        let undo_before = app.undo_len();
        let r = call(
            &mut app,
            &ctx,
            "curves.offsets",
            json!({ "stations": 9, "waterlines": [0.62], "buttocks": [1.0] }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["waterlines_m"], json!([0.62]));
        let rows = r["result"]["stations"].as_array().expect("stations");
        assert_eq!(rows.len(), 9, "{r}");
        let widest = rows
            .iter()
            .filter_map(|row| row["waterline_half_breadths"][0].as_f64())
            .fold(0.0_f64, f64::max);
        assert!(
            (widest - 1.771).abs() < 0.04,
            "half-breadth at T = 0.62: {widest}"
        );
        assert_eq!(
            app.is_dirty(),
            dirty_before,
            "a measurement must not dirty the model"
        );
        assert_eq!(
            app.undo_len(),
            undo_before,
            "a measurement must not push undo"
        );
        for bad in [
            json!({ "waterlines": [] }),
            json!({ "buttocks": [0.0] }),
            json!({ "stations": 1e9 }),
        ] {
            assert_eq!(
                call(&mut app, &ctx, "curves.offsets", bad.clone())["ok"],
                false,
                "{bad}"
            );
        }

        // ---- ui.render writes a PNG ---------------------------------------
        let png_path = scratch("render.png");
        let path_text = png_path.to_string_lossy().to_string();
        let r = call(
            &mut app,
            &ctx,
            "ui.render",
            json!({ "path": path_text, "width": 64, "height": 48, "view": 1, "mode": "zebra" }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["width"], 64);
        assert_eq!(r["result"]["height"], 48);
        let bytes = std::fs::read(&png_path).expect("the PNG was written");
        assert!(bytes.starts_with(&[0x89, b'P', b'N', b'G']), "not a PNG");
        assert_eq!(r["result"]["bytes"], bytes.len());
        let _ = std::fs::remove_file(&png_path);
        for bad in [
            json!({ "width": 10, "height": 10 }),
            json!({ "path": path_text, "width": 0 }),
            json!({ "path": path_text, "width": MAX_RENDER + 1 }),
            json!({ "path": path_text, "height": 10.5 }),
            json!({ "path": path_text, "mode": "hologram" }),
            json!({ "path": path_text, "view": 4 }),
        ] {
            assert_eq!(
                call(&mut app, &ctx, "ui.render", bad.clone())["ok"],
                false,
                "{bad}"
            );
        }
        assert!(
            std::fs::metadata(&png_path).is_err(),
            "a refused render writes nothing"
        );

        // ---- hydro.trim: read-only trim scan --------------------------------
        let dirty_before_r = app.is_dirty();
        let undo_before_r = app.undo_len();
        let r = call(
            &mut app,
            &ctx,
            "hydro.trim",
            json!({ "speed_kn": 10.0, "steps": 5 }),
        );
        assert_eq!(r["ok"], true, "{r}");
        let pts = r["result"]["points"].as_array().expect("points");
        assert_eq!(pts.len(), 5, "{r}");
        let zero = pts
            .iter()
            .find(|p| p["trim_m"].as_f64().unwrap_or(1.0).abs() < 1e-12)
            .expect("an even-keel point");
        assert!(zero["rt_n"].as_f64().unwrap_or(0.0) > 0.0, "{zero}");
        assert_eq!(
            app.is_dirty(),
            dirty_before_r,
            "a scan must not dirty the model"
        );
        assert_eq!(app.undo_len(), undo_before_r, "a scan must not push undo");
        assert_eq!(
            call(&mut app, &ctx, "hydro.trim", json!({ "speed_kn": 0.0 }))["ok"],
            false
        );
        assert_eq!(
            call(
                &mut app,
                &ctx,
                "hydro.trim",
                json!({ "speed_kn": 10.0, "from": 0.4, "to": 0.2 })
            )["ok"],
            false
        );

        // ---- hydro.table: read-only, and the top row is the dock's number ---
        let dirty_before_t = app.is_dirty();
        let undo_before_t = app.undo_len();
        let r = call(&mut app, &ctx, "hydro.table", json!({ "steps": 4 }));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["drafts"], json!(4), "{r}");
        let rows = r["result"]["rows"].as_array().expect("rows");
        let top = rows.last().expect("a top row");
        assert!(
            (top["draft"].as_f64().unwrap_or(0.0) - app.hydro_options().draft).abs() < 1e-9,
            "{top}"
        );
        assert!(top["volume_m3"].as_f64().unwrap_or(0.0) > 0.0, "{top}");
        assert_eq!(
            app.is_dirty(),
            dirty_before_t,
            "a table must not dirty the model"
        );
        assert_eq!(app.undo_len(), undo_before_t, "a table must not push undo");
        let two = call(
            &mut app,
            &ctx,
            "hydro.table",
            json!({ "drafts": [0.4, 0.62] }),
        );
        assert_eq!(two["result"]["drafts"], json!(2), "{two}");
        assert_eq!(
            call(&mut app, &ctx, "hydro.table", json!({ "drafts": [0.0] }))["ok"],
            false
        );

        // ---- model.optimize: an edit, one undo step, the draft follows ------
        let undo_before = app.undo_len();
        let draft_before = app.hydro_options().draft;
        let points_before = app.control_point_count();
        let r = call(
            &mut app,
            &ctx,
            "model.optimize",
            json!({ "speed_kn": 8.0, "vars": ["lb"], "max_evaluations": 6, "level": 1 }),
        );
        assert_eq!(r["ok"], true, "{r}");
        let rep = &r["result"]["report"];
        assert!(
            rep["optimised"]["rt_kn"].as_f64().unwrap_or(f64::MAX)
                <= rep["baseline"]["rt_kn"].as_f64().unwrap_or(0.0) + 1e-12,
            "{r}"
        );
        assert_eq!(
            app.undo_len(),
            undo_before + 1,
            "an optimisation is one snapshot"
        );
        assert!(app.is_dirty(), "the model changed");
        assert_eq!(
            app.control_point_count(),
            points_before,
            "the topology is kept"
        );
        let opt_draft = rep["optimised"]["draft_m"].as_f64().unwrap_or(0.0);
        assert!(
            (app.hydro_options().draft - opt_draft).abs() < 1e-12,
            "the app measures at the new draft"
        );
        // Undo puts the hull back (the draft is the app's own setting).
        assert_eq!(call(&mut app, &ctx, "history.undo", json!({}))["ok"], true);
        assert_eq!(app.undo_len(), undo_before);
        let _ = draft_before;
        assert_eq!(
            call(&mut app, &ctx, "model.optimize", json!({}))["ok"],
            false,
            "speed_kn is required"
        );
        assert_eq!(
            call(
                &mut app,
                &ctx,
                "model.optimize",
                json!({ "speed_kn": 8.0, "vars": ["wibble"] })
            )["ok"],
            false
        );
        assert_eq!(
            app.undo_len(),
            undo_before,
            "a refused optimisation leaves no snapshot"
        );

        // ---- model.transform: a real edit, with undo ------------------------
        let dirty_before = app.is_dirty();
        let undo_before = app.undo_len();
        let r = call(
            &mut app,
            &ctx,
            "model.transform",
            json!({ "lwl": 13.0, "draft": 0.9 }),
        );
        assert_eq!(r["ok"], true, "{r}");
        let rep = &r["result"]["report"];
        assert!(
            (rep["after"]["lwl"].as_f64().unwrap_or(0.0) - 13.0).abs() < 0.05,
            "{r}"
        );
        assert!(
            (rep["after"]["draft"].as_f64().unwrap_or(0.0) - 0.9).abs() < 1e-3,
            "{r}"
        );
        // The app measures at the new draft, and the edit is undoable.
        assert!(
            (app.hydro_options().draft - 0.9).abs() < 1e-3,
            "{}",
            app.hydro_options().draft
        );
        assert_eq!(
            app.undo_len(),
            undo_before + 1,
            "a transform is one snapshot"
        );
        assert!(app.is_dirty(), "the model changed");
        let faces_after = app.face_count();
        assert_eq!(
            faces_after,
            faces_before + 3,
            "a transform keeps the topology: {r}"
        );
        // A mirror is a valid transform; a bad axis and an empty request are not.
        assert_eq!(
            call(&mut app, &ctx, "model.transform", json!({ "mirror": "x" }))["ok"],
            true
        );
        assert_eq!(
            call(&mut app, &ctx, "model.transform", json!({ "mirror": "w" }))["ok"],
            false
        );
        assert_eq!(
            call(&mut app, &ctx, "model.transform", json!({}))["ok"],
            false
        );
        let _ = dirty_before;

        // ---- curves.unfold: read-only plate development ---------------------
        let dirty_before = app.is_dirty();
        let undo_before = app.undo_len();
        let r = call(
            &mut app,
            &ctx,
            "curves.unfold",
            json!({ "axis": "z", "from": 0.2, "to": 0.45, "x_from": 3.0, "x_to": 6.0 }),
        );
        assert_eq!(r["ok"], true, "{r}");
        let plate = &r["result"]["plate"];
        assert!(plate["area_2d_m2"].as_f64().unwrap_or(0.0) > 0.0, "{r}");
        assert!(plate["developable"].as_bool().unwrap_or(false), "{r}");
        assert_eq!(
            app.is_dirty(),
            dirty_before,
            "a measurement must not dirty the model"
        );
        assert_eq!(
            app.undo_len(),
            undo_before,
            "a measurement must not push undo"
        );
        assert_eq!(
            call(&mut app, &ctx, "curves.unfold", json!({ "axis": "w" }))["ok"],
            false
        );
        assert_eq!(
            call(
                &mut app,
                &ctx,
                "curves.unfold",
                json!({ "from": 50.0, "to": 60.0 })
            )["ok"],
            false
        );
        // One layer alone (the Analysis menu's plate development per layer).
        let r = call(&mut app, &ctx, "curves.unfold", json!({ "layer": 0 }));
        assert_eq!(r["ok"], true, "{r}");
        assert!(r["result"]["faces"].as_u64().unwrap_or(0) > 0, "{r}");
        assert_eq!(
            call(&mut app, &ctx, "curves.unfold", json!({ "layer": 99 }))["ok"],
            false
        );

        // ---- model.save / model.open / model.export ------------------------
        let fef_path = scratch("hull.fef");
        let fef_text = fef_path.to_string_lossy().to_string();
        let r = call(&mut app, &ctx, "model.save", json!({ "path": fef_text }));
        assert_eq!(r["ok"], true, "{r}");
        assert!(!app.is_dirty(), "saving clears the dirty flag");
        let points = app.control_point_count();
        let r = call(&mut app, &ctx, "model.open", json!({ "path": fef_text }));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["points"], points);
        assert_eq!(app.path().map(|p| p.to_path_buf()), Some(fef_path.clone()));
        assert_eq!(
            call(
                &mut app,
                &ctx,
                "model.open",
                json!({ "path": "/nonexistent/hull.fef" })
            )["ok"],
            false
        );
        assert_eq!(call(&mut app, &ctx, "model.open", json!({}))["ok"], false);
        let _ = std::fs::remove_file(&fef_path);

        let obj_path = scratch("hull.obj");
        let obj_text = obj_path.to_string_lossy().to_string();
        let r = call(
            &mut app,
            &ctx,
            "model.export",
            json!({ "path": obj_text, "format": "obj" }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert!(
            std::fs::read_to_string(&obj_path).unwrap().contains("v "),
            "an OBJ with vertices"
        );
        let _ = std::fs::remove_file(&obj_path);
        assert_eq!(
            call(
                &mut app,
                &ctx,
                "model.export",
                json!({ "path": obj_text, "format": "tiff" })
            )["ok"],
            false
        );
        assert_eq!(
            call(&mut app, &ctx, "model.export", json!({ "path": obj_text }))["ok"],
            false
        );

        // ---- report.design ------------------------------------------------
        let report_path = scratch("dossier.html");
        let report_text = report_path.to_string_lossy().to_string();
        let r = call(
            &mut app,
            &ctx,
            "report.design",
            json!({ "path": report_text, "draft": 0.62, "kg": 2.2 }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert!(report_path.exists());
        assert!(r["result"]["bytes"].as_u64().unwrap_or(0) > 1000);
        let _ = std::fs::remove_file(&report_path);
        assert_eq!(
            call(&mut app, &ctx, "report.design", json!({}))["ok"],
            false
        );

        // ---- model.load_demo ----------------------------------------------
        let r = call(&mut app, &ctx, "model.load_demo", json!({}));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["symmetric"], false);
        let r = call(
            &mut app,
            &ctx,
            "model.load_demo",
            json!({ "symmetric": true }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["symmetric"], true);
        assert!(
            app.surface().unwrap().layers.iter().any(|l| l.symmetric),
            "a half model"
        );
        assert_eq!(
            call(
                &mut app,
                &ctx,
                "model.load_demo",
                json!({ "symmetric": "yes" })
            )["ok"],
            false
        );

        // ---- model.example -----------------------------------------------
        let undo_before = app.undo_len();
        let r = call(
            &mut app,
            &ctx,
            "model.example",
            json!({ "name": "runabout-6m" }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["kg"], 0.65, "the example's KG reaches the dock");
        assert_eq!(r["result"]["draft"], 0.425);
        assert_eq!(app.project().kg, Some(0.65));
        assert_eq!(app.undo_len(), undo_before + 1, "one undo step");
        for bad in [
            json!({}),
            json!({ "name": "catamaran" }),
            json!({ "name": 3 }),
        ] {
            assert_eq!(call(&mut app, &ctx, "model.example", bad)["ok"], false);
        }
        let r = call(
            &mut app,
            &ctx,
            "model.load_demo",
            json!({ "symmetric": true }),
        );
        assert_eq!(r["ok"], true, "{r}");

        // A symmetric layer models only y >= 0, so a move across the
        // centreline is clamped instead of producing an unmirrorable half.
        let off_centre = app
            .surface()
            .unwrap()
            .points
            .iter()
            .position(|p| p.p.y > 0.1)
            .expect("a point off the centreline");
        let r = call(
            &mut app,
            &ctx,
            "point.move",
            json!({ "index": off_centre, "xyz": [3.0, -2.0, 0.4] }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["clamped"], true, "{r}");
        assert_eq!(r["result"]["point"][1], 0.0, "{r}");
        assert_eq!(app.surface().unwrap().points[off_centre].p.y, 0.0);
    }

    #[test]
    fn hostile_requests_never_panic() {
        let (mut app, ctx) = demo();
        let hostile = [
            json!({}),
            json!({"x": 1e300, "y": -1e300, "width": 1e12, "height": -5, "path": "", "index": 1e30}),
            json!({"xyz": [1e308, 1e308, 1e308], "delta": [f64::MAX, 0.0, 0.0], "steps": 1e12, "edge": [1, 2], "x0": "a"}),
            json!({"key": 5, "button": "sideways", "view": "nope", "analysis": 7, "level": "high", "symmetric": 1}),
            json!({"target": {"x": 1}, "lcg": "nope", "free_trim": "yes", "kg": -1, "draft": "deep"}),
            json!({"edge": [0, 0], "crease": "maybe", "format": "tiff", "mode": [], "path": 7}),
            json!({"index": 0.5, "delta": [], "steps": -1, "delta_scroll": null}),
            json!({"view": [0, 1], "active_view": {}, "shaded": null}),
        ];
        let methods = [
            "ui.inspect",
            "ui.set",
            "ui.view",
            "ui.camera",
            "ui.click",
            "ui.move",
            "ui.drag",
            "ui.scroll",
            "ui.key",
            "ui.render",
            "model.load_demo",
            "model.example",
            "model.generate",
            "model.import_offsets",
            "model.open",
            "model.save",
            "model.export",
            "project.get",
            "project.set",
            "loading.compute",
            "damage.compute",
            "damage.floodable",
            "performance.compute",
            "seakeeping.irregular",
            "point.move",
            "points.move",
            "points.select",
            "points.select_line",
            "edge.crease",
            "layer.list",
            "layer.add",
            "layer.delete",
            "layer.set",
            "layer.assign_faces",
            "hydro.compute",
            "stability.cross_curves",
            "stability.weather",
            "stability.heel",
            "report.design",
            "app.quit",
            "no.such.method",
        ];
        for method in methods {
            for params in &hostile {
                let reply = call(&mut app, &ctx, method, params.clone());
                assert!(
                    reply.get("ok").and_then(Value::as_bool).is_some(),
                    "{method} {params}: {reply}"
                );
            }
        }
        // Params of any other JSON type are refused, not ignored.
        for bad in [json!([1, 2]), json!("x"), json!(7), json!(true)] {
            let reply = call(&mut app, &ctx, "ui.inspect", bad.clone());
            assert_eq!(reply["ok"], false, "{bad}");
        }
        // The refusal is clean: the model and the queues are untouched.
        assert!(app.control_point_count() > 0);
        assert!(app.synthetic_len() <= MAX_SYNTHETIC);
        assert_eq!(
            call(&mut app, &ctx, "app.quit", json!({}))["result"]["quitting"],
            true
        );
    }

    #[test]
    fn tcp_listener_serves_json_lines_round_trip() {
        let listener = spawn_listener("127.0.0.1:0", ControlOptions::default())
            .expect("bind an ephemeral port");
        let addr = listener.addr;
        let rx = listener.receiver;
        let token = listener.token.expect("token");
        assert_ne!(addr.port(), 0, "the listener reports the port it got");
        let (mut app, ctx) = demo();

        let stream = TcpStream::connect(addr).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut reader = BufReader::new(stream.try_clone().expect("clone the stream"));
        let mut writer = stream;

        fn read_reply(reader: &mut BufReader<TcpStream>) -> Value {
            let mut line = String::new();
            reader.read_line(&mut line).expect("a reply line");
            serde_json::from_str(line.trim())
                .unwrap_or_else(|e| panic!("the reply is not JSON: {line:?} ({e})"))
        }

        // Authenticate first
        writer
            .write_all(
                format!("{{\"method\":\"auth\",\"params\":{{\"token\":\"{token}\"}}}}\n")
                    .as_bytes(),
            )
            .unwrap();
        writer.flush().unwrap();
        let auth_reply = read_reply(&mut reader);
        assert_eq!(auth_reply["ok"], true, "{auth_reply}");

        // Send one request and answer it as the window's frame would.
        let exchange = |writer: &mut TcpStream,
                        reader: &mut BufReader<TcpStream>,
                        app: &mut App,
                        request: &str|
         -> Value {
            writer.write_all(request.as_bytes()).unwrap();
            writer.write_all(b"\n").unwrap();
            writer.flush().unwrap();
            let request = rx
                .recv_timeout(Duration::from_secs(5))
                .expect("the request reached the app");
            if let Some(reply) = handle(app, &ctx, &request) {
                request
                    .reply
                    .send(reply)
                    .expect("the app is still listening");
            }
            read_reply(reader)
        };

        let first = exchange(
            &mut writer,
            &mut reader,
            &mut app,
            "{\"method\":\"ui.inspect\",\"params\":{}}",
        );
        assert_eq!(first["ok"], true, "{first}");
        assert_eq!(first["result"]["version"], seacraft_core::VERSION);
        assert_eq!(first["result"]["points"], app.control_point_count());

        // A malformed line is answered by the socket, so the app never sees it.
        writer.write_all(b"not json\n").unwrap();
        writer.flush().unwrap();
        let bad = read_reply(&mut reader);
        assert_eq!(bad["ok"], false, "{bad}");
        assert!(
            bad["error"].as_str().unwrap().contains("invalid JSON"),
            "{bad}"
        );

        // An unknown method is a clean error from `handle`.
        let unknown = exchange(
            &mut writer,
            &mut reader,
            &mut app,
            "{\"method\":\"no.such.method\",\"params\":{}}",
        );
        assert_eq!(unknown["ok"], false, "{unknown}");
        assert!(
            unknown["error"]
                .as_str()
                .unwrap()
                .contains("unknown method"),
            "{unknown}"
        );

        // A line past the cap is refused and the rest of it discarded, so the
        // next request on the same connection still works.
        let mut too_long = vec![b'a'; MAX_LINE + 10];
        too_long.push(b'\n');
        writer.write_all(&too_long).unwrap();
        writer.flush().unwrap();
        let long = read_reply(&mut reader);
        assert_eq!(long["ok"], false, "{long}");
        assert!(long["error"].as_str().unwrap().contains("KiB"), "{long}");
        let again = exchange(
            &mut writer,
            &mut reader,
            &mut app,
            "{\"method\":\"ui.inspect\",\"params\":{}}",
        );
        assert_eq!(again["ok"], true, "{again}");
        assert_eq!(again["result"]["version"], first["result"]["version"]);
    }

    #[test]
    fn wrong_token_rejected_and_connection_closed() {
        let listener =
            spawn_listener("127.0.0.1:0", ControlOptions::default()).expect("spawn listener");
        let stream = TcpStream::connect(listener.addr).expect("connect");
        let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
        let mut writer = stream;

        writer
            .write_all(b"{\"method\":\"auth\",\"params\":{\"token\":\"wrong_token_hex\"}}\n")
            .unwrap();
        writer.flush().unwrap();

        let mut line = String::new();
        let n = reader.read_line(&mut line).expect("read reply");
        assert!(n > 0);
        let reply: Value = serde_json::from_str(line.trim()).expect("json reply");
        assert_eq!(reply["ok"], false);
        assert!(reply["error"].as_str().unwrap().contains("invalid token"));

        // Connection must be closed
        line.clear();
        let eof = reader.read_line(&mut line).expect("read eof");
        assert_eq!(eof, 0, "connection must be closed after failed auth");
    }

    #[test]
    fn right_token_authenticates_and_methods_work() {
        let listener =
            spawn_listener("127.0.0.1:0", ControlOptions::default()).expect("spawn listener");
        let token = listener.token.expect("token");
        let rx = listener.receiver;
        let (mut app, ctx) = demo();

        let stream = TcpStream::connect(listener.addr).expect("connect");
        let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
        let mut writer = stream;

        // 1. Auth succeeds
        writer
            .write_all(
                format!("{{\"method\":\"auth\",\"params\":{{\"token\":\"{token}\"}}}}\n")
                    .as_bytes(),
            )
            .unwrap();
        writer.flush().unwrap();

        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(reply["ok"], true);
        assert_eq!(reply["result"]["authenticated"], true);

        // 2. Next method works
        writer
            .write_all(b"{\"method\":\"ui.inspect\",\"params\":{}}\n")
            .unwrap();
        writer.flush().unwrap();

        let req = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("receive request");
        if let Some(res) = handle(&mut app, &ctx, &req) {
            req.reply.send(res).unwrap();
        }

        line.clear();
        reader.read_line(&mut line).unwrap();
        let inspect_reply: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(inspect_reply["ok"], true);
        assert_eq!(inspect_reply["result"]["version"], seacraft_core::VERSION);
    }

    #[test]
    fn method_before_auth_is_rejected_and_connection_closed() {
        let listener =
            spawn_listener("127.0.0.1:0", ControlOptions::default()).expect("spawn listener");
        let stream = TcpStream::connect(listener.addr).expect("connect");
        let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
        let mut writer = stream;

        writer
            .write_all(b"{\"method\":\"ui.inspect\",\"params\":{}}\n")
            .unwrap();
        writer.flush().unwrap();

        let mut line = String::new();
        let n = reader.read_line(&mut line).expect("read reply");
        assert!(n > 0);
        let reply: Value = serde_json::from_str(line.trim()).expect("json reply");
        assert_eq!(reply["ok"], false);
        assert!(reply["error"]
            .as_str()
            .unwrap()
            .contains("first request must be auth"));

        // Connection must be closed
        line.clear();
        let eof = reader.read_line(&mut line).expect("read eof");
        assert_eq!(eof, 0, "connection must be closed after method before auth");
    }

    #[test]
    fn read_root_violation_rejected() {
        let (mut app, ctx) = demo();
        let dir = std::env::temp_dir().join(format!("seacraft-read-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        app.set_control_roots(seacraft_core::control_auth::ControlRoots::new(
            vec![dir.clone()],
            vec![],
        ));

        // Reading /etc/passwd or /etc/hosts outside the root is rejected
        #[cfg(unix)]
        {
            let target = if std::path::Path::new("/etc/passwd").exists() {
                "/etc/passwd"
            } else {
                "/etc/hosts"
            };
            let r = call(&mut app, &ctx, "model.open", json!({ "path": target }));
            assert_eq!(r["ok"], false);
            assert!(
                r["error"]
                    .as_str()
                    .unwrap()
                    .contains("read-root rule violation"),
                "{r}"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A request is held to the write roots (issue #18): the model's design-data file next to it,
    /// which the request never names, is a link out of the root and is not written through.
    #[cfg(unix)]
    #[test]
    fn model_save_does_not_follow_a_sidecar_link_out_of_the_write_root() {
        let (mut app, ctx) = demo();
        let base = std::env::temp_dir().join(format!("seacraft-held-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (root, outside) = (base.join("root"), base.join("outside"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("kept.json"), "kept").unwrap();
        let path = root.join("hull.fef");
        let sidecar = seacraft_core::project::sidecar_path(&path);
        std::os::unix::fs::symlink(outside.join("kept.json"), &sidecar).unwrap();
        app.set_control_roots(seacraft_core::control_auth::ControlRoots::new(
            vec![],
            vec![root.clone()],
        ));
        let r = call(
            &mut app,
            &ctx,
            "model.save",
            json!({ "path": path.to_string_lossy() }),
        );
        let kept = std::fs::read_to_string(outside.join("kept.json")).unwrap();
        let hull_written = path.is_file();
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(r["ok"], false, "{r}");
        assert!(
            hull_written,
            "hull should be written before the sidecar is refused: {r}"
        );
        let err = r["error"].as_str().unwrap_or("");
        assert!(
            err.contains("hull.seacraft.json"),
            "error should name the sidecar: {r}"
        );
        assert!(
            err.contains("a link that leads out of the write roots"),
            "error should identify the sidecar link refusal: {r}"
        );
        assert_eq!(kept, "kept", "written out of the root through the link");
        assert!(
            seacraft_core::io::write_roots().is_empty(),
            "the request's roots end with it"
        );
    }

    /// A worker answering a request is held to the same write roots as the request.
    #[cfg(unix)]
    #[test]
    fn a_worker_is_held_to_the_requests_write_roots() {
        let base = std::env::temp_dir().join(format!("seacraft-held-work-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (root, outside) = (base.join("root"), base.join("outside"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let root = root.canonicalize().unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        let target = root.join("link").join("out.svg");
        let (tx, rx) = mpsc::channel();
        seacraft_core::io::within_write_roots(std::slice::from_ref(&root), || {
            reply_later(tx, 0, Arc::new(AtomicU64::new(0)), move || {
                seacraft_core::io::write_atomic(&target, "svg").map_err(|e| e.to_string())?;
                Ok(json!({}))
            })
        });
        let answer = rx.recv_timeout(Duration::from_secs(60)).unwrap();
        let landed: Vec<_> = std::fs::read_dir(&outside).unwrap().collect();
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(answer["ok"], false, "{answer}");
        assert!(landed.is_empty(), "{} files outside the root", landed.len());
    }

    #[test]
    fn write_root_violation_with_traversal_rejected() {
        let (mut app, ctx) = demo();
        let dir = std::env::temp_dir().join(format!("seacraft-write-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        app.set_control_roots(seacraft_core::control_auth::ControlRoots::new(
            vec![],
            vec![dir.clone()],
        ));

        // Writing with .. traversal outside root is rejected
        let traversal_path = dir.join("../evil_traversal.fef");
        let r = call(
            &mut app,
            &ctx,
            "model.save",
            json!({ "path": traversal_path.to_string_lossy().to_string() }),
        );
        assert_eq!(r["ok"], false);
        assert!(
            r["error"]
                .as_str()
                .unwrap()
                .contains("write-root rule violation"),
            "{r}"
        );

        let traversal_render = dir.join("../evil_traversal.png");
        let r2 = call(
            &mut app,
            &ctx,
            "ui.render",
            json!({ "path": traversal_render.to_string_lossy().to_string() }),
        );
        assert_eq!(r2["ok"], false);
        assert!(
            r2["error"]
                .as_str()
                .unwrap()
                .contains("write-root rule violation"),
            "{r2}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn control_catches_panics_and_history_mark_restore_works() {
        let (mut app, ctx) = demo();
        let r = call(&mut app, &ctx, "test.panic", json!({}));
        assert_eq!(r["ok"], false);
        assert!(r["error"]
            .as_str()
            .unwrap()
            .contains("internal error: deliberate control panic"));
        // GUI is still running
        let insp = call(&mut app, &ctx, "ui.inspect", json!({}));
        assert_eq!(insp["ok"], true);

        // Test history mark and restore
        let mark_res = call(&mut app, &ctx, "history.mark", json!({}));
        assert_eq!(mark_res["ok"], true);
        let mark = mark_res["result"]["mark"].as_u64().unwrap();

        let original_z = app.surface().unwrap().points[0].p.z;
        let mv = call(
            &mut app,
            &ctx,
            "point.move",
            json!({"index": 0, "xyz": [0.0, 0.0, original_z + 1.0]}),
        );
        assert_eq!(mv["ok"], true);
        assert!((app.surface().unwrap().points[0].p.z - (original_z + 1.0)).abs() < 1e-9);

        let restore = call(&mut app, &ctx, "history.restore", json!({"mark": mark}));
        assert_eq!(restore["ok"], true);
        assert!((app.surface().unwrap().points[0].p.z - original_z).abs() < 1e-9);
    }

    #[test]
    fn ui_set_curve_and_comb_keys_are_separate_and_checked() {
        let (mut app, ctx) = demo();
        let v = call(&mut app, &ctx, "ui.inspect", json!({}));
        let d = &v["result"]["display"];
        assert_eq!(d["curves"], false, "{v}");
        assert_eq!(d["combs"], false);
        assert_eq!(d["stations"], 11);
        assert_eq!(d["buttocks"], 5);
        assert_eq!(d["waterlines"], 7);
        assert_eq!(d["comb_density"], 1);

        // The old key still switches the combs; the curves have their own.
        let r = call(&mut app, &ctx, "ui.set", json!({ "combs": true }));
        assert_eq!(r["ok"], true, "{r}");
        assert!(app.display().combs && !app.display().curves);
        let r = call(
            &mut app,
            &ctx,
            "ui.set",
            json!({ "curves": true, "stations": 21, "buttocks": 9, "waterlines": 13,
                    "comb_scale": 1.5, "comb_density": 2, "messages": true }),
        );
        assert_eq!(r["ok"], true, "{r}");
        let d = &r["result"]["display"];
        assert_eq!(d["curves"], true);
        assert_eq!(d["stations"], 21);
        assert_eq!(d["buttocks"], 9);
        assert_eq!(d["waterlines"], 13);
        assert_eq!(d["comb_scale"], 1.5);
        assert_eq!(d["comb_density"], 2);
        assert_eq!(r["result"]["messages_open"], true);
        for bad in [
            json!({ "stations": 1 }),
            json!({ "stations": 2.5 }),
            json!({ "buttocks": 99 }),
            json!({ "waterlines": "many" }),
            json!({ "comb_scale": 0.0 }),
            json!({ "comb_density": 0 }),
            json!({ "curves": "yes" }),
            json!({ "curves": false, "stations": 0 }),
        ] {
            let r = call(&mut app, &ctx, "ui.set", bad.clone());
            assert_eq!(r["ok"], false, "{bad}: {r}");
        }
        assert!(app.display().curves, "a refused batch changed nothing");
        assert_eq!(app.display().stations, 21);
    }

    #[test]
    fn ui_set_toggles_orientation_and_inspect_reports_it() {
        let (mut app, ctx) = demo();
        let v = call(&mut app, &ctx, "ui.inspect", json!({}));
        assert_eq!(v["result"]["display"]["orientation"], true, "{v}");

        let r = call(&mut app, &ctx, "ui.set", json!({ "orientation": false }));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["display"]["orientation"], false);
        assert!(!app.display().orientation);

        let r = call(&mut app, &ctx, "ui.set", json!({ "orientation": true }));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["display"]["orientation"], true);
        assert!(app.display().orientation);

        let bad = call(&mut app, &ctx, "ui.set", json!({ "orientation": "yes" }));
        assert_eq!(bad["ok"], false, "{bad}");
        assert!(app.display().orientation);
    }

    #[test]
    fn ui_set_sets_hidden_net_and_inspect_reports_it() {
        let (mut app, ctx) = demo();
        let v = call(&mut app, &ctx, "ui.inspect", json!({}));
        assert_eq!(v["result"]["display"]["hidden_net"], "dimmed", "{v}");

        for (key, expected) in [
            ("hidden", crate::render::HiddenNet::Hidden),
            ("same", crate::render::HiddenNet::Same),
            ("dimmed", crate::render::HiddenNet::Dimmed),
        ] {
            let r = call(&mut app, &ctx, "ui.set", json!({ "hidden_net": key }));
            assert_eq!(r["ok"], true, "{r}");
            assert_eq!(r["result"]["display"]["hidden_net"], key);
            assert_eq!(app.display().hidden_net, expected);
        }

        let bad = call(&mut app, &ctx, "ui.set", json!({ "hidden_net": "ghost" }));
        assert_eq!(bad["ok"], false, "{bad}");
        let err = bad["error"].as_str().unwrap_or("");
        assert!(
            err.contains("dimmed") && err.contains("hidden") && err.contains("same"),
            "error must list dimmed, hidden, same: {err:?}"
        );
        assert_eq!(app.display().hidden_net, crate::render::HiddenNet::Dimmed);

        let non_str = call(&mut app, &ctx, "ui.set", json!({ "hidden_net": true }));
        assert_eq!(non_str["ok"], false, "{non_str}");
    }

    #[test]
    fn ui_set_toggles_station_focus_and_inspect_reports_it() {
        let (mut app, ctx) = demo();
        let v = call(&mut app, &ctx, "ui.inspect", json!({}));
        assert_eq!(v["result"]["display"]["station_focus"], true, "{v}");

        let r = call(&mut app, &ctx, "ui.set", json!({ "station_focus": false }));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["display"]["station_focus"], false);
        assert!(!app.display().station_focus);

        let r = call(&mut app, &ctx, "ui.set", json!({ "station_focus": true }));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["display"]["station_focus"], true);
        assert!(app.display().station_focus);

        let bad = call(&mut app, &ctx, "ui.set", json!({ "station_focus": "yes" }));
        assert_eq!(bad["ok"], false, "{bad}");
        assert!(app.display().station_focus);
    }

    #[test]
    fn a_failed_model_open_is_a_logged_error_in_inspect() {
        let (mut app, ctx) = demo();
        let missing = std::env::temp_dir().join(format!(
            "seacraft-control-missing-{}.fef",
            std::process::id()
        ));
        let r = call(
            &mut app,
            &ctx,
            "model.open",
            json!({ "path": missing.to_string_lossy() }),
        );
        assert_eq!(r["ok"], false, "{r}");
        assert!(
            r["error"].as_str().unwrap().starts_with("Cannot read"),
            "{r}"
        );
        let v = call(&mut app, &ctx, "ui.inspect", json!({}));
        assert_eq!(v["result"]["status_level"], "error", "{v}");
        assert_eq!(v["result"]["messages"][0]["level"], "error", "{v}");
    }

    #[test]
    fn ui_set_panel_keys_choose_the_analysis_dock_tab() {
        let (mut app, ctx) = demo();
        let v = call(&mut app, &ctx, "ui.inspect", json!({}));
        assert_eq!(v["result"]["analysis_dock"], true, "{v}");
        assert_eq!(v["result"]["dock_tab"], "hydro");
        assert_eq!(v["result"]["dock_wide"], false);

        // The old per-panel keys select the tab of the one dock.
        let r = call(&mut app, &ctx, "ui.set", json!({ "loading_panel": true }));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["dock_tab"], "loading");
        assert_eq!(app.dock_tab(), crate::app::DesignDock::Loading);
        assert!(app.show_loading());
        let r = call(&mut app, &ctx, "ui.set", json!({ "damage_panel": true }));
        assert_eq!(r["result"]["dock_tab"], "damage");
        assert!(app.show_damage() && !app.show_loading());
        // Hiding the active tab returns the dock to Hydrostatics.
        let r = call(&mut app, &ctx, "ui.set", json!({ "damage_panel": false }));
        assert_eq!(r["result"]["dock_tab"], "hydro");
        assert_eq!(r["result"]["analysis_dock"], true);

        // The dock itself, its tab by name and the wide toggle.
        let r = call(
            &mut app,
            &ctx,
            "ui.set",
            json!({ "dock_tab": "windage", "dock_wide": true }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert!(app.show_windage() && app.dock_wide());
        let r = call(&mut app, &ctx, "ui.set", json!({ "analysis_dock": false }));
        assert_eq!(r["result"]["analysis_dock"], false);
        assert!(!app.show_windage(), "a hidden dock shows no tab");
        assert_eq!(app.design_dock(), None);
        // Showing a tab shows the dock again.
        call(
            &mut app,
            &ctx,
            "ui.set",
            json!({ "performance_panel": true }),
        );
        assert_eq!(app.design_dock(), Some(crate::app::DesignDock::Performance));
        for bad in [
            json!({ "dock_tab": "bonjean" }),
            json!({ "dock_tab": 2 }),
            json!({ "analysis_dock": "yes" }),
            json!({ "dock_wide": 1 }),
        ] {
            let r = call(&mut app, &ctx, "ui.set", bad.clone());
            assert_eq!(r["ok"], false, "{bad}: {r}");
        }
    }

    #[test]
    fn ui_set_maximised_fills_the_central_area_with_the_active_view() {
        let (mut app, ctx) = demo();
        let v = call(&mut app, &ctx, "ui.inspect", json!({}));
        assert_eq!(v["result"]["maximised"], false, "{v}");
        let r = call(
            &mut app,
            &ctx,
            "ui.set",
            json!({ "active_view": 2, "maximised": true }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["maximised"], true);
        assert_eq!(app.maximised(), Some(2), "the active view is maximised");
        // Drawn, the plan view takes the whole central area.
        for _ in 0..2 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1600.0, 1000.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.draw(ui));
            out.textures_delta.clear();
        }
        assert_eq!(app.viewport_rect(2), app.central_rect());
        assert_eq!(app.viewport_rect(0), egui::Rect::NOTHING);
        let r = call(&mut app, &ctx, "ui.set", json!({ "maximised": false }));
        assert_eq!(r["result"]["maximised"], false);
        assert_eq!(app.maximised(), None);
        let r = call(&mut app, &ctx, "ui.set", json!({ "maximised": "yes" }));
        assert_eq!(r["ok"], false, "{r}");
    }

    #[test]
    fn point_move_and_the_inspector_share_one_path() {
        let (mut app, ctx) = demo();
        let before = app.surface().unwrap().points[5].p;
        let target = before + Vec3::new(0.0, 0.0, 0.25);
        // The Inspector's action lands exactly where `point.move` does.
        app.apply_inspector_action(crate::panels::InspectorAction::Move {
            index: 5,
            to: target,
        });
        assert_eq!(app.surface().unwrap().points[5].p, target);
        assert_eq!(app.undo_len(), 1);
        let r = call(
            &mut app,
            &ctx,
            "point.move",
            json!({ "index": 5, "xyz": [before.x, before.y, before.z] }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["undo_len"], 2);
        assert_eq!(app.surface().unwrap().points[5].p, before);
        assert_eq!(app.selected(), Some(5));
    }

    #[test]
    fn performance_compute_positive() {
        let (mut app, ctx) = demo();
        let set_res = call(
            &mut app,
            &ctx,
            "ui.set",
            json!({ "performance_panel": true }),
        );
        assert_eq!(set_res["ok"], true);
        assert!(app.show_performance());

        let res = call(
            &mut app,
            &ctx,
            "performance.compute",
            json!({
                "speed_kn": 0.0,
                "lambda_max": 10.0,
            }),
        );
        assert_eq!(res["ok"], true, "{res}");
        let r = &res["result"];
        let rows = r["resistance"]["rows"].as_array().expect("rows array");
        assert!(!rows.is_empty(), "resistance table must not be empty");
        let row_6kn = rows
            .iter()
            .find(|row| (row["speed_kn"].as_f64().unwrap_or(0.0) - 6.0).abs() < 1e-3)
            .expect("row at 6 kn");
        let rt_6kn = row_6kn["rt_kn"].as_f64().expect("rt_kn at 6 kn");
        assert!(
            rt_6kn > 0.0 && rt_6kn.is_finite(),
            "rt_kn must be finite positive: {rt_6kn}"
        );

        let freqs = r["raos"]["frequencies"]
            .as_array()
            .expect("raos frequencies");
        assert!(!freqs.is_empty());
        let longest = freqs
            .iter()
            .max_by(|a, b| {
                let la = a["lambda_over_l"].as_f64().unwrap_or(0.0);
                let lb = b["lambda_over_l"].as_f64().unwrap_or(0.0);
                la.total_cmp(&lb)
            })
            .expect("longest wavelength point");
        assert!(longest["lambda_over_l"].as_f64().unwrap() >= 10.0 - 1e-4);
        let heave = longest["heave_amp"].as_f64().expect("heave_amp");
        assert!(
            (heave - 1.0).abs() <= 0.05,
            "heave at longest wavelength must be ~1 (got {heave})"
        );
    }

    #[test]
    fn model_transform_takes_scale_and_translate_over_control() {
        let (mut app, ctx) = demo();
        let before = app.surface().unwrap().points[5].p;
        let r = call(
            &mut app,
            &ctx,
            "model.transform",
            json!({"scale": [1.1, 1.0, 1.0], "translate": [0.5, 0.0, 0.0]}),
        );
        assert_eq!(r["ok"], true, "{r}");
        let after = app.surface().unwrap().points[5].p;
        assert!(after.x != before.x, "x moved: {before:?} -> {after:?}");
        assert!((after.z - before.z).abs() < 1e-12);
    }

    #[test]
    fn explicit_cross_curves_match_the_core_and_leave_the_dock_alone() {
        use seacraft_core::stability::{cross_curves, StabilityCondition};
        let (mut app, ctx) = demo();
        let r = call(
            &mut app,
            &ctx,
            "stability.cross_curves",
            json!({"kg": 1.0, "heels": [0.0, 30.0], "displacements": [10.0], "draft": 0.62}),
        );
        assert_eq!(r["ok"], true, "{r}");
        let res = &r["result"];
        assert_eq!(res["heels_deg"], json!([0.0, 30.0]), "{res}");
        let kn = res["curves"][1]["points"][0]["kn"]
            .as_f64()
            .expect("kn at 30");
        let mut base = app.hydro_options().clone();
        base.draft = 0.62;
        let hull = seacraft_core::hydro::Hull::new(app.surface().unwrap(), base.subdivision);
        let want = cross_curves(
            &hull,
            &[30.0],
            &[10.0],
            &StabilityCondition::fixed(1.0, base.trim),
            &base,
        );
        assert!((kn - want[0].points[0].kn.unwrap()).abs() < 1e-9);
        assert!(app.cross_curves().is_none(), "the dock was not recomputed");
        assert_eq!(app.kg(), demo().0.kg(), "the dock KG is unchanged");
    }

    #[test]
    fn a_refused_topology_edit_leaves_no_undo_entry() {
        let (mut app, ctx) = demo();
        let before = app.undo_len();
        // Points 0 and 1 are not two corners of face 5 that can be joined.
        let r = call(
            &mut app,
            &ctx,
            "model.insert_edge",
            json!({"face": 5, "a": 0, "b": 1}),
        );
        assert_eq!(r["ok"], false, "{r}");
        assert_eq!(app.undo_len(), before);
    }

    #[test]
    fn weather_and_seakeeping_default_to_the_app_state() {
        use seacraft_core::project::Project;
        use seacraft_core::weather::WindageItem;
        let (mut app, ctx) = demo();
        app.set_project(Project {
            windage: vec![WindageItem {
                name: "Mast".into(),
                area_m2: 2.0,
                z_centroid: 4.0,
                profile: None,
            }],
            ..Default::default()
        });
        let r = call(&mut app, &ctx, "stability.weather", json!({"kg": 1.0}));
        assert_eq!(r["ok"], true, "{r}");
        let extra = r["result"]["extra_windage_area_m2"]
            .as_f64()
            .or_else(|| r["result"]["weather"]["extra_windage_area_m2"].as_f64());
        assert_eq!(extra, Some(2.0), "{r}");

        app.set_kg(1.3);
        let sk = |app: &mut App, extra: Value| {
            let mut p = json!({"speed_kn": 0.0, "lambda_min": 1.0, "lambda_max": 3.0});
            if let (Some(o), Some(e)) = (p.as_object_mut(), extra.as_object()) {
                o.extend(e.clone());
            }
            let r = call(app, &ctx, "seakeeping.compute", p);
            assert_eq!(r["ok"], true, "{r}");
            r["result"]["coefficients"][0]["c55"].as_f64().expect("c55")
        };
        // C55 carries ρg∇(KB − KG): the default must be the app's KG.
        let by_default = sk(&mut app, json!({}));
        assert_eq!(by_default, sk(&mut app, json!({"kg": 1.3})));
        assert_ne!(by_default, sk(&mut app, json!({"kg": 0.0})));
    }

    #[test]
    fn resistance_and_planing_take_a_level() {
        let (mut app, ctx) = demo();
        for method in ["resistance.compute", "planing.compute"] {
            let r = call(
                &mut app,
                &ctx,
                method,
                json!({"level": 1, "speeds": [20.0]}),
            );
            assert_eq!(r["ok"], true, "{method}: {r}");
            let r = call(&mut app, &ctx, method, json!({"level": 9}));
            assert_eq!(r["ok"], false, "{method} refuses level 9: {r}");
        }
    }

    #[test]
    fn undoing_a_transform_restores_the_measurement_draft() {
        let (mut app, ctx) = demo();
        let draft = app.hydro_options().draft;
        let r = call(
            &mut app,
            &ctx,
            "model.transform",
            json!({"draft": draft * 1.5}),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert!(
            (app.hydro_options().draft - draft).abs() > 1e-3,
            "draft moved"
        );
        app.undo();
        assert_eq!(app.hydro_options().draft, draft);
        app.redo();
        assert!((app.hydro_options().draft - draft).abs() > 1e-3);
    }

    #[test]
    fn restoring_a_mark_rolls_the_project_back_too() {
        let (mut app, ctx) = demo();
        let mark = call(&mut app, &ctx, "history.mark", json!({}));
        assert_eq!(mark["ok"], true, "{mark}");
        let id = mark["result"]["mark"].clone();
        let project = json!({
            "format": "seacraft-project",
            "version": 1,
            "windage": [{"name": "Mast", "area_m2": 1.0, "z_centroid": 2.0}],
        });
        let r = call(&mut app, &ctx, "project.set", json!({"project": project}));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(app.project().windage.len(), 1);
        let r = call(&mut app, &ctx, "history.restore", json!({"mark": id}));
        assert_eq!(r["ok"], true, "{r}");
        assert!(
            app.project().windage.is_empty(),
            "the project edit was rolled back"
        );
    }

    #[test]
    fn layer_methods_list_add_set_assign_and_delete() {
        let (mut app, ctx) = demo();
        let list = call(&mut app, &ctx, "layer.list", json!({}));
        assert_eq!(list["ok"], true, "{list}");
        let layers = list["result"]["layers"].as_array().unwrap();
        let names: Vec<&str> = layers.iter().map(|l| l["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["Bottom", "Topsides", "Transom"]);
        assert_eq!(list["result"]["active"], 0);
        assert!(layers.iter().all(|l| l["faces"].as_u64().unwrap() > 0));
        assert_eq!(layers[0]["density_kg_m3"], 2400.0);

        // Add: a new active layer, one undo step.
        let r = call(&mut app, &ctx, "layer.add", json!({ "name": "Spray rail" }));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["layer"], 3);
        assert_eq!(r["result"]["active"], 3);
        assert_eq!(r["result"]["undo_len"], 1);
        let r = call(&mut app, &ctx, "layer.add", json!({ "name": "Bottom" }));
        assert_eq!(r["ok"], false, "a taken name: {r}");

        // Set: every property in one step, by index or by id.
        let r = call(
            &mut app,
            &ctx,
            "layer.set",
            json!({
                "layer": 3, "name": "Rubbing strake", "color": "#4fa86a",
                "visible": false, "developable": true, "symmetric": false,
                "use_for_intersections": false, "use_in_hydrostatics": true,
                "show_in_linesplan": false, "density_kg_m3": 1500, "thickness_m": 0.02,
            }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["undo_len"], 2);
        let l = &app.surface().unwrap().layers[3];
        assert_eq!(l.name, "Rubbing strake");
        assert_eq!(l.color, 0x4f_a8_6a);
        assert!(!l.visible && l.developable && !l.symmetric);
        assert!(!l.use_for_intersections && !l.show_in_linesplan);
        assert_eq!((l.density, l.thickness), (1500.0, 0.02));
        let id = l.id;
        let r = call(
            &mut app,
            &ctx,
            "layer.set",
            json!({ "layer_id": id, "move": "up", "active": true }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["layer"], 2);
        assert_eq!(r["result"]["active"], 2);
        assert_eq!(app.surface().unwrap().layers[2].name, "Rubbing strake");
        // Refusals leave nothing behind.
        let undo = app.undo_len();
        for bad in [
            json!({ "layer": 2, "colour": 5 }),
            json!({ "layer": 2, "color": "green" }),
            json!({ "layer": 2, "color": 16_777_216 }),
            json!({ "layer": 2, "move": "sideways" }),
            json!({ "layer": 2, "density_kg_m3": -1 }),
            json!({ "layer": 2, "visible": "yes" }),
            json!({ "layer": 2, "layer_id": id }),
            json!({ "layer": 9 }),
            json!({ "layer_id": 999 }),
            json!({ "name": "no layer given" }),
        ] {
            let r = call(&mut app, &ctx, "layer.set", bad.clone());
            assert_eq!(r["ok"], false, "{bad}: {r}");
        }
        assert_eq!(app.undo_len(), undo);

        // Assign faces: the hydrostatics do not move when the layers share
        // the flags that matter.
        app.recompute_hydrostatics();
        let volume = app.hydrostatics().unwrap().volume_m3;
        let r = call(
            &mut app,
            &ctx,
            "layer.assign_faces",
            json!({ "faces": [0, 2], "layer": 1 }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["moved_faces"], 2);
        assert_eq!(app.surface().unwrap().face_layer[0], 1);
        app.recompute_hydrostatics();
        assert_eq!(app.hydrostatics().unwrap().volume_m3, volume);
        let r = call(
            &mut app,
            &ctx,
            "layer.assign_faces",
            json!({ "face": 4, "layer_id": id }),
        );
        assert_eq!(r["ok"], true, "{r}");
        for bad in [
            json!({ "faces": [0.5], "layer": 0 }),
            json!({ "faces": [100000], "layer": 0 }),
            json!({ "faces": [0], "face": 1, "layer": 0 }),
            json!({ "layer": 0 }),
            json!({ "faces": [0] }),
        ] {
            let r = call(&mut app, &ctx, "layer.assign_faces", bad.clone());
            assert_eq!(r["ok"], false, "{bad}: {r}");
        }

        // Delete: refused while the layer has faces, unless they move.
        let r = call(&mut app, &ctx, "layer.delete", json!({ "layer": 0 }));
        assert_eq!(r["ok"], false, "{r}");
        assert!(
            r["error"].as_str().unwrap().contains("move_faces_to"),
            "{r}"
        );
        let r = call(
            &mut app,
            &ctx,
            "layer.delete",
            json!({ "layer": 2, "move_faces_to": 3 }),
        );
        assert_eq!(r["ok"], true, "{r}");
        let list = call(&mut app, &ctx, "layer.list", json!({}));
        let names: Vec<&str> = list["result"]["layers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["Bottom", "Topsides", "Transom"]);
        app.surface().unwrap().validate().expect("consistent");
        // Ctrl+Z walks the whole session back.
        while app.undo_len() > 0 {
            app.undo();
        }
        assert_eq!(app.layer_count(), 3);
        assert_eq!(app.surface().unwrap().layer_face_counts()[1], 32);
    }

    #[test]
    fn points_move_shifts_a_group_and_refuses_empty_or_out_of_range() {
        // By hand: shifting points 2 and 5 by (0.25, 0.0, 0.1) adds that vector to each.
        let (mut app, ctx) = demo();
        let before_2 = app.surface().unwrap().points[2].p;
        let before_5 = app.surface().unwrap().points[5].p;
        let r = call(
            &mut app,
            &ctx,
            "points.move",
            json!({ "points": [2, 5], "delta": [0.25, 0.0, 0.1] }),
        );
        assert_eq!(r["ok"], true, "{r}");
        let moved = r["result"]["moved"].as_array().expect("moved array");
        assert_eq!(moved.len(), 2, "{r}");
        assert_eq!(moved[0]["point"], 2);
        assert_eq!(moved[1]["point"], 5);
        let delta = Vec3::new(0.25, 0.0, 0.1);
        assert!((app.surface().unwrap().points[2].p - (before_2 + delta)).length() < 1e-12);
        assert!((app.surface().unwrap().points[5].p - (before_5 + delta)).length() < 1e-12);
        assert_eq!(app.undo_len(), 1);
        assert_eq!(app.selection().points(), &[2, 5]);
        assert_eq!(app.selected(), Some(5));

        // Empty list and out-of-range indices are refused without changing the model.
        for bad in [
            json!({ "points": [], "delta": [1.0, 0.0, 0.0] }),
            json!({ "points": [2, 99999], "delta": [1.0, 0.0, 0.0] }),
            json!({ "points": [-1], "delta": [1.0, 0.0, 0.0] }),
        ] {
            let r = call(&mut app, &ctx, "points.move", bad.clone());
            assert_eq!(r["ok"], false, "{bad}: {r}");
        }
        assert_eq!(app.undo_len(), 1);
        assert!((app.surface().unwrap().points[2].p - (before_2 + delta)).length() < 1e-12);
    }

    #[test]
    fn point_move_and_points_move_support_connected_presets_and_reach_m() {
        // Closed-form oracle: `MovePlan::connected` on the same surface with the same preset and reach.
        use seacraft_core::connected::preset_from_json;
        use seacraft_core::netlines::NetLines;
        use seacraft_core::netmove::MovePlan;

        let (mut app, ctx) = demo();
        // Even if the user's remembered choice in storage has connected editing on,
        // control commands without `"connected"` stay rigid.
        let storage_path = scratch("connected-storage.json");
        let mut storage = crate::recent::JsonFileStorage::open(&storage_path);
        (crate::recent::ConnectedChoice {
            on: true,
            preset: "Blend both ways".into(),
            reach_m: Some(5.0),
        })
        .save(&mut storage);
        app.set_storage(Box::new(storage));

        let rigid_seed = 14;
        let rigid_before = app.surface().unwrap().points[rigid_seed].p;
        let rigid_target = rigid_before + Vec3::new(0.0, 0.0, 0.2);
        let r = call(
            &mut app,
            &ctx,
            "point.move",
            json!({ "index": rigid_seed, "xyz": [rigid_target.x, rigid_target.y, rigid_target.z] }),
        );
        assert_eq!(r["ok"], true, "{r}");
        let rigid_moved = r["result"]["moved"].as_array().expect("moved array");
        assert_eq!(
            rigid_moved.len(),
            1,
            "absent connected is a rigid move of only the seed"
        );
        assert_eq!(rigid_moved[0]["point"], rigid_seed);
        app.undo();

        // 1. `point.move` with built-in `"Blend lengthwise"`.
        let surface_before = app.surface().unwrap().clone();
        let seed = 14;
        let target = surface_before.points[seed].p + Vec3::new(0.1, 0.2, 0.3);
        let preset = preset_from_json(&json!("Blend lengthwise")).unwrap();
        let expected_plan = MovePlan::connected(
            &surface_before,
            &NetLines::of(&surface_before),
            &[seed],
            &preset,
            preset.reach.metres(&surface_before),
        );
        let expected_moved =
            serde_json::to_value(expected_plan.positions_to(seed, target)).unwrap();
        assert!(
            expected_moved.as_array().unwrap().len() > 1,
            "preset pulls lengthwise followers"
        );

        let r = call(
            &mut app,
            &ctx,
            "point.move",
            json!({
                "index": seed,
                "xyz": [target.x, target.y, target.z],
                "connected": "Blend lengthwise",
            }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["index"], seed);
        assert_eq!(r["result"]["point"], json!([target.x, target.y, target.z]));
        assert_eq!(r["result"]["clamped"], false);
        assert_eq!(r["result"]["moved"], expected_moved);
        assert_eq!(r["result"]["undo_len"], 1);
        app.undo();
        for (a, b) in app
            .surface()
            .unwrap()
            .points
            .iter()
            .zip(&surface_before.points)
        {
            assert_eq!(a.p, b.p, "one undo restores seed and all followers");
        }

        // 2. `points.move` with inline preset object and `reach_m` override.
        let inline = json!({
            "name": "inline",
            "reach": {"m": 3.0},
            "falloff": "linear",
            "spread": "lengthwise",
        });
        let inline_preset = preset_from_json(&inline).unwrap();
        let delta = Vec3::new(0.0, 0.15, 0.25);
        let expected_inline = serde_json::to_value(
            MovePlan::connected(
                &surface_before,
                &NetLines::of(&surface_before),
                &[14, 15],
                &inline_preset,
                3.0,
            )
            .positions(delta),
        )
        .unwrap();
        let r = call(
            &mut app,
            &ctx,
            "points.move",
            json!({
                "points": [14, 15],
                "delta": [delta.x, delta.y, delta.z],
                "connected": inline,
            }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["moved"], expected_inline);
        assert_eq!(app.undo_len(), 1);
        app.undo();

        // 3. `reach_m` overrides the preset's own reach.
        let expected_override = serde_json::to_value(
            MovePlan::connected(
                &surface_before,
                &NetLines::of(&surface_before),
                &[14],
                &preset,
                1.8,
            )
            .positions(delta),
        )
        .unwrap();
        assert_ne!(
            expected_override,
            serde_json::to_value(
                MovePlan::connected(
                    &surface_before,
                    &NetLines::of(&surface_before),
                    &[14],
                    &preset,
                    preset.reach.metres(&surface_before),
                )
                .positions(delta),
            )
            .unwrap()
        );
        let r = call(
            &mut app,
            &ctx,
            "points.move",
            json!({
                "points": [14],
                "delta": [delta.x, delta.y, delta.z],
                "connected": "Blend lengthwise",
                "reach_m": 1.8,
            }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["moved"], expected_override);
        let _ = std::fs::remove_file(storage_path);
    }

    #[test]
    fn connected_move_on_half_demo_hull_respects_centreline_and_refuses_bad_args() {
        // On the symmetric half demo hull (`y >= 0`), a connected move with negative dy
        // clamps every moved point to `y >= 0` and locks every centreline follower at `y = 0.0`.
        use seacraft_core::connected::preset_from_json;

        let (mut app, ctx) = demo();
        let r = call(
            &mut app,
            &ctx,
            "model.load_demo",
            json!({ "symmetric": true }),
        );
        assert_eq!(r["ok"], true, "{r}");
        let surface_before = app.surface().unwrap().clone();
        // Find a starboard point near a centreline neighbour on the same station.
        let seed = (0..surface_before.points.len())
            .find(|&i| {
                let p = surface_before.points[i].p;
                p.x > 3.0 && p.x < 9.0 && p.y > 0.1 && p.y < 1.2
            })
            .expect("starboard seed near centreline");

        let r = call(
            &mut app,
            &ctx,
            "points.move",
            json!({
                "points": [seed],
                "delta": [0.1, -3.0, 0.2],
                "connected": "Blend both ways",
                "reach_m": 4.0,
            }),
        );
        assert_eq!(r["ok"], true, "{r}");
        let moved = r["result"]["moved"].as_array().expect("moved array");
        assert!(moved.len() > 2, "connected move has followers");
        let mut saw_centreline_follower = false;
        for entry in moved {
            let idx = entry["point"].as_u64().unwrap() as usize;
            let from_y = entry["from"]["y"].as_f64().unwrap();
            let to_y = entry["to"]["y"].as_f64().unwrap();
            let to_x = entry["to"]["x"].as_f64().unwrap();
            let from_x = entry["from"]["x"].as_f64().unwrap();
            assert!(to_y >= 0.0, "point {idx} crossed y = 0: {entry}");
            if idx != seed && from_y.abs() <= 1e-9 {
                saw_centreline_follower = true;
                assert_eq!(to_y, 0.0, "centreline follower {idx} must stay on y = 0");
                assert!(to_x > from_x, "centreline follower {idx} still moves in x");
            }
        }
        assert!(
            saw_centreline_follower,
            "at least one centreline follower moved"
        );
        for p in &app.surface().unwrap().points {
            assert!(p.p.y >= 0.0, "surface point below y = 0: {:?}", p.p);
        }

        // Invalid `connected` or `reach_m` returns the exact error and leaves the model and undo stack untouched.
        let snap_points: Vec<Vec3> = app.surface().unwrap().points.iter().map(|p| p.p).collect();
        let undo_before = app.undo_len();
        for (method, bad_params, check_preset_err) in [
            (
                "point.move",
                json!({ "index": seed, "xyz": [1.0, 1.0, 1.0], "connected": "Smudge" }),
                Some(json!("Smudge")),
            ),
            (
                "points.move",
                json!({ "points": [seed], "delta": [0.1, 0.0, 0.0], "connected": 3 }),
                Some(json!(3)),
            ),
            (
                "point.move",
                json!({ "index": seed, "xyz": [1.0, 1.0, 1.0], "connected": "Nudge", "reach_m": 0 }),
                None,
            ),
            (
                "points.move",
                json!({ "points": [seed], "delta": [0.1, 0.0, 0.0], "connected": "Nudge", "reach_m": -1.0 }),
                None,
            ),
            (
                "points.move",
                json!({ "points": [seed], "delta": [0.1, 0.0, 0.0], "reach_m": 0 }),
                None,
            ),
        ] {
            let r = call(&mut app, &ctx, method, bad_params.clone());
            assert_eq!(r["ok"], false, "{method} {bad_params}: {r}");
            if let Some(val) = check_preset_err {
                let want = preset_from_json(&val).unwrap_err();
                assert_eq!(r["error"].as_str().unwrap(), want);
            }
        }
        assert_eq!(app.undo_len(), undo_before);
        let after_points: Vec<Vec3> = app.surface().unwrap().points.iter().map(|p| p.p).collect();
        assert_eq!(after_points, snap_points);
    }

    #[test]
    fn points_select_and_select_line_round_trip_and_reject_bad_input() {
        let (mut app, ctx) = demo();

        // Replace selection with [3, 7, 2] -> 2 becomes active, matches ui.inspect.
        let r = call(
            &mut app,
            &ctx,
            "points.select",
            json!({ "points": [3, 7, 2] }),
        );
        assert_eq!(r["ok"], true, "{r}");
        let insp = call(&mut app, &ctx, "ui.inspect", json!({}));
        assert_eq!(r["result"]["selected_point"], json!(2));
        assert_eq!(r["result"]["selected_points"], json!([3, 7, 2]));
        assert_eq!(
            r["result"]["selected_point"],
            insp["result"]["selected_point"]
        );
        assert_eq!(
            r["result"]["selected_points"],
            insp["result"]["selected_points"]
        );

        // Reject out-of-range index without changing the existing selection.
        let bad_idx = app.control_point_count();
        for bad in [
            json!({ "points": [4, bad_idx] }),
            json!({ "points": [-1] }),
            json!({ "points": [1.5] }),
            json!({}),
            json!({ "points": "nope" }),
        ] {
            let err = call(&mut app, &ctx, "points.select", bad.clone());
            assert_eq!(err["ok"], false, "{bad}: {err}");
            assert_eq!(app.selected(), Some(2));
            assert_eq!(app.selection().points(), &[3, 7, 2]);
        }

        // `points.select_line` on the full demo hull (11 points per station, 9 per lengthwise line):
        // pick a point on midship station x = 5.20.
        let mid = app
            .surface()
            .unwrap()
            .points
            .iter()
            .position(|p| (p.p.x - 5.20).abs() < 1e-6 && p.p.y > 1.0 && p.p.z < 0.8)
            .expect("midship bilge point");
        let r = call(&mut app, &ctx, "points.select", json!({ "points": [mid] }));
        assert_eq!(r["ok"], true, "{r}");

        let st = call(
            &mut app,
            &ctx,
            "points.select_line",
            json!({ "kind": "station" }),
        );
        assert_eq!(st["ok"], true, "{st}");
        assert_eq!(st["result"]["selected_point"], json!(mid));
        assert_eq!(
            st["result"]["selected_points"].as_array().unwrap().len(),
            11
        );

        let lw = call(
            &mut app,
            &ctx,
            "points.select_line",
            json!({ "kind": "lengthwise" }),
        );
        assert_eq!(lw["ok"], true, "{lw}");
        assert_eq!(lw["result"]["selected_point"], json!(mid));
        // 11 from station + 8 other points on the lengthwise line = 19.
        assert_eq!(
            lw["result"]["selected_points"].as_array().unwrap().len(),
            19
        );

        // Invalid kind leaves selection unchanged.
        let bad_kind = call(
            &mut app,
            &ctx,
            "points.select_line",
            json!({ "kind": "diagonal" }),
        );
        assert_eq!(bad_kind["ok"], false, "{bad_kind}");

        // Empty list clears selection.
        let cleared = call(&mut app, &ctx, "points.select", json!({ "points": [] }));
        assert_eq!(cleared["ok"], true, "{cleared}");
        assert_eq!(cleared["result"]["selected_point"], Value::Null);
        assert_eq!(cleared["result"]["selected_points"], json!([]));

        // `points.select_line` with no active point is an error.
        let no_active = call(
            &mut app,
            &ctx,
            "points.select_line",
            json!({ "kind": "station" }),
        );
        assert_eq!(no_active["ok"], false, "{no_active}");

        // With no model loaded, both return errors without panicking.
        let mut empty_app = App::headless_empty();
        assert_eq!(
            call(
                &mut empty_app,
                &ctx,
                "points.select",
                json!({ "points": [] })
            )["ok"],
            false
        );
        assert_eq!(
            call(
                &mut empty_app,
                &ctx,
                "points.select_line",
                json!({ "kind": "station" })
            )["ok"],
            false
        );
    }

    /// Review focus 3: an agent attached to the window gets the wave pattern too, and its files go
    /// only where the window lets agents write.
    #[test]
    fn waves_compute_answers_for_the_window() {
        let (mut app, ctx) = demo();
        let (dirty, undo) = (app.is_dirty(), app.undo_len());
        let r = call(
            &mut app,
            &ctx,
            "waves.compute",
            json!({ "fn": 0.3, "spacing": 0.5 }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["backend"], "app", "{r}");
        assert!(
            (r["result"]["froude"].as_f64().unwrap() - 0.3).abs() < 1e-9,
            "{r}"
        );
        let warnings = r["result"]["warnings"].to_string();
        assert!(warnings.contains("wetted transom"), "{r}");
        assert_eq!((app.is_dirty(), app.undo_len()), (dirty, undo), "read-only");

        let dir = std::env::temp_dir().join(format!("seacraft-waves-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        app.set_control_roots(seacraft_core::control_auth::ControlRoots::new(
            vec![],
            vec![dir.clone()],
        ));
        let inside = dir.join("w.svg");
        let r = call(
            &mut app,
            &ctx,
            "waves.compute",
            json!({ "fn": 0.3, "spacing": 0.5, "svg_path": inside.to_string_lossy() }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert!(inside.exists());
        let outside =
            std::env::temp_dir().join(format!("seacraft-waves-out-{}.svg", std::process::id()));
        let r = call(
            &mut app,
            &ctx,
            "waves.compute",
            json!({ "fn": 0.3, "svg_path": outside.to_string_lossy() }),
        );
        assert_eq!(r["ok"], false, "{r}");
        assert!(!outside.exists());
        let r = call(
            &mut app,
            &ctx,
            "waves.compute",
            json!({ "fn": 0.3, "speed": 8.0 }),
        );
        assert_eq!(r["ok"], false, "{r}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `stability.heel` measures on the app's own model with the dock KG,
    /// as the MCP tool `heel_equilibrium` does headless.
    #[test]
    fn stability_heel_answers_on_the_app_model() {
        let (mut app, ctx) = demo();
        app.set_kg(2.2);
        let r = call(
            &mut app,
            &ctx,
            "stability.heel",
            json!({ "weights": [{"mass_t": 0.5, "x": 4.0, "y": 0.8, "z": 1.5}], "heel": 10.0 }),
        );
        assert_eq!(r["ok"], true, "{r}");
        let res = &r["result"];
        assert_eq!(res["backend"], "app", "{res}");
        assert_eq!(res["equilibrium"]["kind"], "stable", "{res}");
        assert!(res["equilibrium"]["state"]["heel_deg"].as_f64().unwrap() > 0.0);
        assert!((res["start"]["kg_m"].as_f64().unwrap() - 2.2).abs() < 1e-12);
        assert!(res["at_heel"]["lever_m"].is_f64(), "{res}");
        let dirty = app.is_dirty();
        let r = call(
            &mut app,
            &ctx,
            "stability.heel",
            json!({ "weights": [{"mass_t": 0.0, "x": 4.0, "y": 0.8, "z": 1.5}] }),
        );
        assert_eq!(r["ok"], false, "{r}");
        assert_eq!(app.is_dirty(), dirty, "read-only");
    }

    /// `ui.set {"heel": true}` opens the Heel view in the drawer, `false` closes it.
    #[test]
    fn ui_set_heel_opens_and_closes_the_view() {
        use crate::analysis_views::AnalysisView;
        let (mut app, ctx) = demo();
        let r = call(&mut app, &ctx, "ui.set", json!({ "heel": true }));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(app.analysis_view(), Some(AnalysisView::Heel));
        let r = call(&mut app, &ctx, "ui.set", json!({ "heel": false }));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(app.analysis_view(), None);
        assert_eq!(
            call(&mut app, &ctx, "ui.set", json!({ "heel": 1 }))["ok"],
            false
        );
    }

    #[test]
    fn stability_heel_runs_off_the_window_thread() {
        let (mut app, ctx) = demo();
        app.set_kg(2.2);
        let (tx, rx) = mpsc::channel();
        let req = ControlRequest::new(
            "stability.heel",
            json!({ "weights": [{"mass_t": 0.5, "x": 4.0, "y": 0.8, "z": 1.5}] }),
            tx,
        );
        assert!(
            handle(&mut app, &ctx, &req).is_none(),
            "valid stability.heel is answered by a worker"
        );
        let inspect = call(&mut app, &ctx, "ui.inspect", json!({}));
        assert_eq!(inspect["ok"], true, "{inspect}");
        let r = rx.recv_timeout(Duration::from_secs(60)).expect("a reply");
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["model_changed"], false, "{r}");
        assert!(r["result"]["revision"].is_u64(), "{r}");

        let (tx, _rx) = mpsc::channel();
        let bad = ControlRequest::new(
            "stability.heel",
            json!({ "weights": [{"mass_t": 0.0, "x": 4.0, "y": 0.8, "z": 1.5}] }),
            tx,
        );
        let r = handle(&mut app, &ctx, &bad).expect("invalid input fails on window thread");
        assert_eq!(r["ok"], false, "{r}");
    }

    #[test]
    fn report_design_honours_optional_locale() {
        let (mut app, ctx) = demo();
        let dir =
            std::env::temp_dir().join(format!("seacraft-control-i18n-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        app.set_control_roots(seacraft_core::control_auth::ControlRoots::new(
            vec![],
            vec![dir.clone()],
        ));

        let path = dir.join("report-tr.html");
        let r = call(
            &mut app,
            &ctx,
            "report.design",
            json!({ "path": path.to_string_lossy(), "kg": 2.2, "level": 1, "locale": "tr" }),
        );
        assert_eq!(r["ok"], true, "{r}");
        let html = std::fs::read_to_string(&path).unwrap();
        assert!(html.contains("<html lang=\"tr\">"), "{html}");
        assert!(html.contains("Ana Boyutlar ve Özellikler"), "{html}");

        let bad = call(
            &mut app,
            &ctx,
            "report.design",
            json!({ "path": path.to_string_lossy(), "locale": "xx" }),
        );
        assert_eq!(bad["ok"], false, "{bad}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An omitted `locale` means English for a connected linesplan export, whatever the window's
    /// language and whatever other options are passed, as for the headless MCP tools.
    #[test]
    fn model_export_linesplan_defaults_to_english_whatever_the_window_language() {
        let (mut app, ctx) = demo();
        app.set_locale(seacraft_core::i18n::Locale::Tr);
        let dir = std::env::temp_dir().join(format!(
            "seacraft-control-linesplan-locale-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        app.set_control_roots(seacraft_core::control_auth::ControlRoots::new(
            vec![],
            vec![dir.clone()],
        ));
        let cases = [
            ("bare.svg", json!({}), false),
            ("stations.svg", json!({ "stations": 10 }), false),
            ("tr.svg", json!({ "locale": "tr" }), true),
            ("en.svg", json!({ "locale": "en", "stations": 10 }), false),
        ];
        for (name, extra, turkish) in cases {
            let path = dir.join(name);
            let mut params = json!({ "path": path.to_string_lossy(), "format": "svg" });
            for (k, v) in extra.as_object().unwrap() {
                params[k] = v.clone();
            }
            let r = call(&mut app, &ctx, "model.export", params);
            assert_eq!(r["ok"], true, "{name}: {r}");
            let svg = std::fs::read_to_string(&path).unwrap();
            assert_eq!(svg.contains("Posta planı"), turkish, "{name}");
            assert_eq!(svg.contains("Body plan"), !turkish, "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- damage.floodable ----------------------------------------------

    /// The demo hull's floodable-length tests: a saved layout of one permeability and two bulkheads.
    fn floodable_demo(
        edit: impl FnOnce(&mut seacraft_core::floodable::FloodableSettings),
    ) -> (App, egui::Context) {
        let (mut app, ctx) = demo();
        app.set_subdivision_level(1);
        let mut s = seacraft_core::floodable::FloodableSettings::default();
        s.options.permeabilities = vec![0.85];
        s.options.bulkheads = vec![4.0, 8.0];
        s.options.factor = Some(0.5);
        edit(&mut s);
        app.project_mut_for_test().floodable = Some(s);
        (app, ctx)
    }

    fn floodable_condition(name: &str) -> seacraft_core::loading::LoadingCondition {
        seacraft_core::loading::LoadingCondition {
            name: name.into(),
            lightship: seacraft_core::loading::WeightItem {
                name: "Lightship".into(),
                mass_t: 10.0,
                x: 4.2,
                y: 0.0,
                z: 1.0,
            },
            items: Vec::new(),
            tanks: Vec::new(),
            windage_extra: Vec::new(),
            bilge: Default::default(),
            downflooding_deg: None,
        }
    }

    #[test]
    fn floodable_reply_timeout_is_the_workers() {
        assert_eq!(reply_timeout("damage.floodable"), WORKER_TIMEOUT);
    }

    #[test]
    fn floodable_uses_the_layout() {
        let (mut app, ctx) = floodable_demo(|_| {});
        let (tx, rx) = mpsc::channel();
        let req = ControlRequest::new("damage.floodable", json!({}), tx);
        assert!(
            handle(&mut app, &ctx, &req).is_none(),
            "answered by a worker"
        );
        let r = rx.recv_timeout(Duration::from_secs(60)).expect("a reply");
        assert_eq!(r["ok"], true, "{r}");
        let res = &r["result"];
        assert_eq!(res["layout"], "project", "{res}");
        assert_eq!(res["backend"], "app");
        assert_eq!(res["written"], Value::Null);
        assert_eq!(res["factor"], 0.5);
        assert_eq!(res["curves"].as_array().unwrap().len(), 1);
        assert_eq!(res["curves"][0]["checks"].as_array().unwrap().len(), 3);
        assert!(res["revision"].is_u64(), "{res}");
        assert_eq!(res["model_changed"], false);
    }

    #[test]
    fn floodable_overrides_are_not_written() {
        let (mut app, ctx) = floodable_demo(|_| {});
        let before = app.project().clone();
        let r = call(
            &mut app,
            &ctx,
            "damage.floodable",
            json!({ "permeabilities": [0.6, 0.95], "margin_m": 0.1, "factor": 0.8, "bulkheads": [6.0] }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["curves"].as_array().unwrap().len(), 2);
        assert_eq!(r["result"]["factor"], 0.8);
        assert_eq!(
            r["result"]["curves"][0]["checks"].as_array().unwrap().len(),
            2
        );
        assert_eq!(app.project(), &before, "the project is not changed");
    }

    #[test]
    fn floodable_use_layout_false_ignores_it() {
        let (mut app, ctx) = floodable_demo(|_| {});
        let r = call(
            &mut app,
            &ctx,
            "damage.floodable",
            json!({ "use_layout": false }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["layout"], "none");
        assert_eq!(
            r["result"]["curves"].as_array().unwrap().len(),
            3,
            "the default permeabilities"
        );
        assert_eq!(
            r["result"]["curves"][0]["checks"].as_array().unwrap().len(),
            0
        );
        let bad = call(
            &mut app,
            &ctx,
            "damage.floodable",
            json!({ "use_layout": "no" }),
        );
        assert_eq!(bad["ok"], false, "{bad}");
        let bad = call(
            &mut app,
            &ctx,
            "damage.floodable",
            json!({ "condition": 3 }),
        );
        assert_eq!(bad["ok"], false, "{bad}");
    }

    #[test]
    fn floodable_both_condition_and_displacement_is_refused() {
        let (mut app, ctx) = floodable_demo(|_| {});
        let r = call(
            &mut app,
            &ctx,
            "damage.floodable",
            json!({ "condition": "x", "displacement_t": 10.0 }),
        );
        assert_eq!(r["ok"], false, "{r}");
        assert!(r["error"].as_str().unwrap().contains("not both"), "{r}");
    }

    #[test]
    fn floodable_a_missing_saved_condition_is_named() {
        let (mut app, ctx) = floodable_demo(|s| s.condition = Some("Gone".into()));
        let r = call(&mut app, &ctx, "damage.floodable", json!({}));
        assert_eq!(r["ok"], false, "{r}");
        assert!(r["error"].as_str().unwrap().contains("`Gone`"), "{r}");
    }

    #[test]
    fn floodable_displacement_overrides_a_missing_saved_condition() {
        let (mut app, ctx) = floodable_demo(|s| s.condition = Some("Gone".into()));
        let r = call(
            &mut app,
            &ctx,
            "damage.floodable",
            json!({ "displacement_t": 8.0, "lcg": 5.5 }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert!(
            (r["result"]["displacement_t"].as_f64().unwrap() - 8.0).abs() < 1e-9,
            "{r}"
        );
        // An explicit condition that exists overrides it too.
        app.project_mut_for_test()
            .loading_conditions
            .push(floodable_condition("Light"));
        let r = call(
            &mut app,
            &ctx,
            "damage.floodable",
            json!({ "condition": "Light" }),
        );
        assert_eq!(r["ok"], true, "{r}");
    }

    #[test]
    fn floodable_omitted_factor_keeps_the_saved_one() {
        let (mut app, ctx) = floodable_demo(|_| {});
        let r = call(
            &mut app,
            &ctx,
            "damage.floodable",
            json!({ "factor": null, "margin_m": 0.05 }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["factor"], 0.5);
        let bad = call(&mut app, &ctx, "damage.floodable", json!({ "factor": 1.5 }));
        assert_eq!(bad["ok"], false, "{bad}");
    }

    #[test]
    fn floodable_explicit_empty_bulkheads_clear_the_check() {
        let (mut app, ctx) = floodable_demo(|_| {});
        let r = call(
            &mut app,
            &ctx,
            "damage.floodable",
            json!({ "bulkheads": [] }),
        );
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(
            r["result"]["curves"][0]["checks"].as_array().unwrap().len(),
            0
        );
        let bad = call(
            &mut app,
            &ctx,
            "damage.floodable",
            json!({ "bulkheads": [8.0, 4.0] }),
        );
        assert_eq!(bad["ok"], false, "{bad}");
    }

    #[test]
    fn floodable_saved_bulkhead_outside_is_not_judged_explicit_is_refused() {
        let (mut app, ctx) = floodable_demo(|s| s.options.bulkheads = vec![4.0, 400.0]);
        let r = call(&mut app, &ctx, "damage.floodable", json!({}));
        assert_eq!(r["ok"], true, "{r}");
        let checks = r["result"]["curves"][0]["checks"].as_array().unwrap();
        assert_eq!(checks.last().unwrap()["passed"], Value::Null, "{r}");
        let bad = call(
            &mut app,
            &ctx,
            "damage.floodable",
            json!({ "bulkheads": [4.0, 400.0] }),
        );
        assert_eq!(bad["ok"], false, "{bad}");
    }

    #[test]
    fn floodable_svg_path_outside_write_roots_is_refused() {
        let (mut app, ctx) = floodable_demo(|_| {});
        let dir =
            std::env::temp_dir().join(format!("seacraft-control-fl-roots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        app.set_control_roots(seacraft_core::control_auth::ControlRoots::new(
            vec![],
            vec![dir.clone()],
        ));
        let outside =
            std::env::temp_dir().join(format!("seacraft-fl-outside-{}.svg", std::process::id()));
        let (tx, _rx) = mpsc::channel();
        let req = ControlRequest::new(
            "damage.floodable",
            json!({ "svg_path": outside.to_string_lossy() }),
            tx,
        );
        let r = handle(&mut app, &ctx, &req).expect("refused on the window thread");
        assert_eq!(r["ok"], false, "{r}");
        assert!(!outside.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn floodable_svg_path_written_in_english_by_default() {
        let (mut app, ctx) = floodable_demo(|_| {});
        app.set_locale(seacraft_core::i18n::Locale::Tr);
        let dir =
            std::env::temp_dir().join(format!("seacraft-control-fl-svg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        app.set_control_roots(seacraft_core::control_auth::ControlRoots::new(
            vec![],
            vec![dir.clone()],
        ));
        for (name, locale, turkish) in [("en.svg", None, false), ("tr.svg", Some("tr"), true)] {
            let path = dir.join(name);
            let mut params = json!({ "svg_path": path.to_string_lossy() });
            if let Some(l) = locale {
                params["locale"] = json!(l);
            }
            let r = call(&mut app, &ctx, "damage.floodable", params);
            assert_eq!(r["ok"], true, "{r}");
            assert!(
                r["result"]["written"].as_str().unwrap().ends_with(name),
                "{r}"
            );
            let svg = std::fs::read_to_string(&path).unwrap();
            assert_eq!(svg.contains("Margin line"), !turkish, "{name}");
            assert_eq!(svg.contains("Sınır hattı"), turkish, "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn floodable_ui_set_opens_and_closes_the_view() {
        use crate::analysis_views::AnalysisView;
        let (mut app, ctx) = demo();
        let r = call(&mut app, &ctx, "ui.set", json!({ "floodable": true }));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(app.analysis_view(), Some(AnalysisView::Floodable));
        let r = call(&mut app, &ctx, "ui.set", json!({ "floodable": false }));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(app.analysis_view(), None);
        let bad = call(&mut app, &ctx, "ui.set", json!({ "floodable": 1 }));
        assert_eq!(bad["ok"], false, "{bad}");
    }
}
