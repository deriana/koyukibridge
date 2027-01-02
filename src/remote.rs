//! Remote Screenshot (`koyuki.remote`) using platform-native capture and `ByteStream`.

use anyhow::{Context, Result, anyhow};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::{SinkExt, StreamExt};
use koyuki_ipc::{IpcClient, StreamOpenNotice};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::fs;
use tokio::io::AsyncWriteExt;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tracing::{info, warn};

pub const CHANNEL_REMOTE: &str = "koyuki.remote";
pub const CHANNEL_REMOTE_INPUT: &str = "koyuki.remote.input";
const CHUNK_SIZE: usize = 64 * 1024;
pub const MAX_INPUT_LINE_BYTES: usize = 2048;
pub const MAX_MOVE_DELTA: i32 = 4000;
pub const MAX_MOUSE_TO: i32 = 65535;
pub const MAX_SCROLL_DELTA: i32 = 200;
pub const MAX_KEY_TYPE_BYTES: usize = 512;

fn default_remote_channel() -> String {
    CHANNEL_REMOTE.to_string()
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MediaAction {
    PlayPause,
    Stop,
    Next,
    Prev,
    VolUp,
    VolDown,
    Mute,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InputAction {
    MouseMove { dx: i32, dy: i32 },
    MouseTo { x: i32, y: i32 },
    MouseClick { button: String },
    MouseButton { button: String, down: bool },
    MouseScroll {
        dy: i32,
        #[serde(default)]
        dx: i32,
    },
    KeyType { text: String },
    KeyCombo { keys: String },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NowPlaying {
    pub active: bool,
    pub playing: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub app: String,
    pub position_ms: u64,
    pub duration_ms: u64,
    #[serde(default)]
    pub artwork_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RemoteCommand {
    ScreenshotRequest {
        request_id: String,
        #[serde(default = "default_remote_channel")]
        reply_channel: String,
    },
    PeekRequest {
        request_id: String,
        reply_channel: String,
        #[serde(default = "default_peek_frames")]
        frames: u32,
        #[serde(default = "default_peek_interval_ms")]
        interval_ms: u64,
    },
    Media {
        action: MediaAction,
    },
    MediaStatusRequest {
        request_id: String,
        #[serde(default = "default_remote_channel")]
        reply_channel: String,
    },
    Input {
        action: InputAction,
    },
    VolumeRequest {
        request_id: String,
        reply_channel: String,
    },
    VolumeSet {
        level: u8,
    },
}

fn default_peek_frames() -> u32 {
    5
}

fn default_peek_interval_ms() -> u64 {
    1000
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScreenshotMeta {
    #[serde(rename = "type")]
    pub kind: String,
    pub request_id: String,
    pub format: String,
    pub size: u64,
}

static REQ_SEQ: AtomicU64 = AtomicU64::new(1);

fn new_request_id() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = REQ_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("shot-{}-{ms}-{seq}", std::process::id())
}

pub fn reply_channel_for(request_id: &str) -> String {
    format!("{CHANNEL_REMOTE}.{request_id}")
}

/// Capture the primary screen as PNG bytes using built-in OS tooling (zero extra native crates).
pub fn capture_screen_png() -> Result<Vec<u8>> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = std::process::Command::new("grim").arg("-").output()
            && out.status.success()
            && !out.stdout.is_empty()
        {
            return Ok(out.stdout);
        }
        // X11 fallback when not running under Wayland/Hyprland.
        let out = std::process::Command::new("scrot")
            .arg("-")
            .output()
            .context("neither `grim` (Wayland) nor `scrot` (X11) is available")?;
        if out.status.success() && !out.stdout.is_empty() {
            return Ok(out.stdout);
        }
        Err(anyhow!("screenshot command failed: {}", String::from_utf8_lossy(&out.stderr)))
    }

    #[cfg(target_os = "windows")]
    {
        let tmp = std::env::temp_dir().join(format!("{}.png", new_request_id()));
        let escaped = tmp.to_string_lossy().replace('\'', "''");
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms,System.Drawing; \
             $b=[System.Windows.Forms.SystemInformation]::VirtualScreen; \
             $bmp=New-Object System.Drawing.Bitmap($b.Width,$b.Height); \
             $g=[System.Drawing.Graphics]::FromImage($bmp); \
             $g.CopyFromScreen($b.Location,[System.Drawing.Point]::Empty,$b.Size); \
             $bmp.Save('{escaped}',[System.Drawing.Imaging.ImageFormat]::Png); \
             $g.Dispose(); $bmp.Dispose()"
        );
        let status = crate::sys::powershell()
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .status()
            .context("failed to run PowerShell screenshot capture")?;
        if !status.success() {
            let _ = std::fs::remove_file(&tmp);
            return Err(anyhow!("PowerShell screenshot capture exited with {status}"));
        }
        let bytes = std::fs::read(&tmp).context("failed to read captured screenshot PNG")?;
        let _ = std::fs::remove_file(&tmp);
        Ok(bytes)
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        Err(anyhow!("remote screenshot not implemented on this OS"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Modifier {
    Ctrl,
    Alt,
    Shift,
    Super,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCode {
    Letter(char),
    Digit(char),
    Fn(u8),
    Enter,
    Escape,
    Space,
    Tab,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    Minus,
    Equal,
    Comma,
    Period,
    Slash,
    Semicolon,
    BracketLeft,
    BracketRight,
    PrintScreen,
    CapsLock,
    Super,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCombo {
    pub modifiers: Vec<Modifier>,
    pub key: KeyCode,
}

/// Parse a `ctrl+alt+shift+super+<key>` combination, rejecting unknown tokens.
pub fn parse_key_combo(raw: &str) -> Result<ParsedCombo> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("empty key combo"));
    }
    let mut modifiers = Vec::new();
    let mut main_key: Option<KeyCode> = None;

    for part in trimmed.split('+') {
        let tok = part.trim().to_ascii_lowercase();
        if tok.is_empty() {
            return Err(anyhow!("invalid empty token in key combo '{raw}'"));
        }
        let modifier = match tok.as_str() {
            "ctrl" | "control" => Some(Modifier::Ctrl),
            "alt" => Some(Modifier::Alt),
            "shift" => Some(Modifier::Shift),
            "super" | "meta" | "win" | "logo" => Some(Modifier::Super),
            _ => None,
        };
        if let Some(m) = modifier {
            if !modifiers.contains(&m) {
                modifiers.push(m);
            }
            continue;
        }
        if main_key.is_some() {
            return Err(anyhow!("key combo '{raw}' has more than one main key"));
        }
        let parsed = match tok.as_str() {
            "enter" | "return" => KeyCode::Enter,
            "escape" | "esc" => KeyCode::Escape,
            "space" => KeyCode::Space,
            "tab" => KeyCode::Tab,
            "backspace" | "bksp" => KeyCode::Backspace,
            "delete" | "del" => KeyCode::Delete,
            "insert" | "ins" => KeyCode::Insert,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "pageup" | "pgup" => KeyCode::PageUp,
            "pagedown" | "pgdn" => KeyCode::PageDown,
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "minus" | "-" => KeyCode::Minus,
            "equal" | "=" => KeyCode::Equal,
            "comma" | "," => KeyCode::Comma,
            "period" | "." => KeyCode::Period,
            "slash" | "/" => KeyCode::Slash,
            "semicolon" | ";" => KeyCode::Semicolon,
            "bracketleft" | "[" => KeyCode::BracketLeft,
            "bracketright" | "]" => KeyCode::BracketRight,
            "printscreen" | "prtsc" => KeyCode::PrintScreen,
            "capslock" => KeyCode::CapsLock,
            s if s.len() == 1 => {
                let c = s.chars().next().unwrap();
                if c.is_ascii_lowercase() {
                    KeyCode::Letter(c)
                } else if c.is_ascii_digit() {
                    KeyCode::Digit(c)
                } else {
                    return Err(anyhow!("unknown key '{tok}' in combo '{raw}'"));
                }
            }
            s if s.starts_with('f') => {
                let n: u8 = s[1..]
                    .parse()
                    .map_err(|_| anyhow!("unknown key '{tok}' in combo '{raw}'"))?;
                if (1..=12).contains(&n) {
                    KeyCode::Fn(n)
                } else {
                    return Err(anyhow!("unsupported function key '{tok}' in combo '{raw}'"));
                }
            }
            _ => return Err(anyhow!("unknown key '{tok}' in combo '{raw}'")),
        };
        main_key = Some(parsed);
    }

    let key = match main_key {
        Some(k) => k,
        None if modifiers.len() == 1 && modifiers[0] == Modifier::Super => {
            modifiers.clear();
            KeyCode::Super
        }
        None => return Err(anyhow!("key combo '{raw}' needs a key")),
    };
    Ok(ParsedCombo { modifiers, key })
}

fn validate_button(button: &str) -> Result<&str> {
    match button {
        "left" | "right" | "middle" => Ok(button),
        other => Err(anyhow!("unknown mouse button '{other}' (expected left, right, or middle)")),
    }
}

pub fn validate_input_action(action: &InputAction) -> Result<()> {
    match action {
        InputAction::MouseMove { dx, dy } => {
            if dx.abs() > MAX_MOVE_DELTA || dy.abs() > MAX_MOVE_DELTA {
                return Err(anyhow!(
                    "mouse_move delta ({dx}, {dy}) exceeds bound {MAX_MOVE_DELTA}"
                ));
            }
        }
        InputAction::MouseTo { x, y } => {
            if !(0..=MAX_MOUSE_TO).contains(x) || !(0..=MAX_MOUSE_TO).contains(y) {
                return Err(anyhow!(
                    "mouse_to ({x}, {y}) out of range 0..={MAX_MOUSE_TO}"
                ));
            }
        }
        InputAction::MouseClick { button } | InputAction::MouseButton { button, .. } => {
            validate_button(button)?;
        }
        InputAction::MouseScroll { dy, dx } => {
            if dy.abs() > MAX_SCROLL_DELTA || dx.abs() > MAX_SCROLL_DELTA {
                return Err(anyhow!(
                    "mouse_scroll delta ({dx}, {dy}) exceeds bound {MAX_SCROLL_DELTA}"
                ));
            }
        }
        InputAction::KeyType { text } => {
            if text.len() > MAX_KEY_TYPE_BYTES {
                return Err(anyhow!("key_type text exceeds {MAX_KEY_TYPE_BYTES} bytes"));
            }
        }
        InputAction::KeyCombo { keys } => {
            parse_key_combo(keys)?;
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
mod win_input {
    use super::{KeyCode, MediaAction, Modifier, ParsedCombo};
    use anyhow::{Result, anyhow};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
        KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
        MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
        MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput, VK_BACK, VK_CAPITAL, VK_CONTROL, VK_DELETE,
        VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_HOME, VK_INSERT, VK_LEFT, VK_LWIN,
        VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP, VK_MENU,
        VK_NEXT, VK_OEM_1, VK_OEM_2, VK_OEM_4, VK_OEM_6, VK_OEM_COMMA, VK_OEM_MINUS,
        VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SNAPSHOT,
        VK_SPACE, VK_TAB, VK_UP, VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP,
    };

    const WHEEL_DELTA: i32 = 120;

    fn send_inputs(inputs: &[INPUT]) -> Result<()> {
        if inputs.is_empty() {
            return Ok(());
        }
        let sent = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            )
        };
        if sent as usize != inputs.len() {
            return Err(anyhow!(
                "SendInput delivered {sent}/{} events (target window may be elevated/UAC)",
                inputs.len()
            ));
        }
        Ok(())
    }

    fn mouse_event(dx: i32, dy: i32, mouse_data: u32, flags: u32) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: mouse_data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn vk_event(vk: u16, up: bool) -> INPUT {
        // These share their codes with the numeric keypad. Without the flag Windows takes them for
        // keypad keys and, with Num Lock on, drops Shift (so Shift+Left would not select).
        let extended = matches!(
            vk,
            VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_PRIOR | VK_NEXT
                | VK_INSERT | VK_DELETE
        );
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: if up { KEYEVENTF_KEYUP } else { 0 }
                        | if extended { KEYEVENTF_EXTENDEDKEY } else { 0 },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn unicode_event(unit: u16, up: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: 0,
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE | if up { KEYEVENTF_KEYUP } else { 0 },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    pub fn mouse_move(dx: i32, dy: i32) -> Result<()> {
        send_inputs(&[mouse_event(dx, dy, 0, MOUSEEVENTF_MOVE)])
    }

    pub fn mouse_to(x: i32, y: i32) -> Result<()> {
        // Without MOUSEEVENTF_VIRTUALDESK, 0..=65535 maps strictly to the primary monitor.
        send_inputs(&[mouse_event(x, y, 0, MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_MOVE)])
    }

    pub fn mouse_button(button: &str, down: bool) -> Result<()> {
        let flag = match (button, down) {
            ("left", true) => MOUSEEVENTF_LEFTDOWN,
            ("left", false) => MOUSEEVENTF_LEFTUP,
            ("right", true) => MOUSEEVENTF_RIGHTDOWN,
            ("right", false) => MOUSEEVENTF_RIGHTUP,
            ("middle", true) => MOUSEEVENTF_MIDDLEDOWN,
            ("middle", false) => MOUSEEVENTF_MIDDLEUP,
            _ => return Err(anyhow!("unknown mouse button '{button}'")),
        };
        send_inputs(&[mouse_event(0, 0, 0, flag)])
    }

    pub fn mouse_click(button: &str) -> Result<()> {
        let (down, up) = match button {
            "left" => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
            "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
            "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
            _ => return Err(anyhow!("unknown mouse button '{button}'")),
        };
        send_inputs(&[mouse_event(0, 0, 0, down), mouse_event(0, 0, 0, up)])
    }

    pub fn mouse_scroll(dy: i32, dx: i32) -> Result<()> {
        let mut events = Vec::with_capacity(2);
        if dy != 0 {
            events.push(mouse_event(0, 0, (dy * WHEEL_DELTA) as u32, MOUSEEVENTF_WHEEL));
        }
        if dx != 0 {
            events.push(mouse_event(0, 0, (dx * WHEEL_DELTA) as u32, MOUSEEVENTF_HWHEEL));
        }
        send_inputs(&events)
    }

    pub fn key_type(text: &str) -> Result<()> {
        let mut events = Vec::with_capacity(text.len() * 2);
        for unit in text.encode_utf16() {
            events.push(unicode_event(unit, false));
            events.push(unicode_event(unit, true));
        }
        send_inputs(&events)
    }

    fn modifier_vk(m: Modifier) -> u16 {
        match m {
            Modifier::Ctrl => VK_CONTROL,
            Modifier::Alt => VK_MENU,
            Modifier::Shift => VK_SHIFT,
            Modifier::Super => VK_LWIN,
        }
    }

    fn key_vk(k: KeyCode) -> u16 {
        match k {
            KeyCode::Letter(c) => (c.to_ascii_uppercase() as u8) as u16,
            KeyCode::Digit(c) => (c as u8) as u16,
            KeyCode::Fn(n) => VK_F1 + (n - 1) as u16,
            KeyCode::Enter => VK_RETURN,
            KeyCode::Escape => VK_ESCAPE,
            KeyCode::Space => VK_SPACE,
            KeyCode::Tab => VK_TAB,
            KeyCode::Backspace => VK_BACK,
            KeyCode::Delete => VK_DELETE,
            KeyCode::Insert => VK_INSERT,
            KeyCode::Home => VK_HOME,
            KeyCode::End => VK_END,
            KeyCode::PageUp => VK_PRIOR,
            KeyCode::PageDown => VK_NEXT,
            KeyCode::Up => VK_UP,
            KeyCode::Down => VK_DOWN,
            KeyCode::Left => VK_LEFT,
            KeyCode::Right => VK_RIGHT,
            KeyCode::Minus => VK_OEM_MINUS,
            KeyCode::Equal => VK_OEM_PLUS,
            KeyCode::Comma => VK_OEM_COMMA,
            KeyCode::Period => VK_OEM_PERIOD,
            KeyCode::Slash => VK_OEM_2,
            KeyCode::Semicolon => VK_OEM_1,
            KeyCode::BracketLeft => VK_OEM_4,
            KeyCode::BracketRight => VK_OEM_6,
            KeyCode::PrintScreen => VK_SNAPSHOT,
            KeyCode::CapsLock => VK_CAPITAL,
            KeyCode::Super => VK_LWIN,
        }
    }

    pub fn key_combo(combo: &ParsedCombo) -> Result<()> {
        let mut events = Vec::with_capacity(combo.modifiers.len() * 2 + 2);
        for &m in &combo.modifiers {
            events.push(vk_event(modifier_vk(m), false));
        }
        let main = key_vk(combo.key);
        events.push(vk_event(main, false));
        events.push(vk_event(main, true));
        for &m in combo.modifiers.iter().rev() {
            events.push(vk_event(modifier_vk(m), true));
        }
        send_inputs(&events)
    }

    pub fn media(action: MediaAction) -> Result<()> {
        let vk = match action {
            MediaAction::PlayPause => VK_MEDIA_PLAY_PAUSE,
            MediaAction::Stop => VK_MEDIA_STOP,
            MediaAction::Next => VK_MEDIA_NEXT_TRACK,
            MediaAction::Prev => VK_MEDIA_PREV_TRACK,
            MediaAction::VolUp => VK_VOLUME_UP,
            MediaAction::VolDown => VK_VOLUME_DOWN,
            MediaAction::Mute => VK_VOLUME_MUTE,
        };
        send_inputs(&[vk_event(vk, false), vk_event(vk, true)])
    }
}

#[cfg(target_os = "linux")]
mod linux_input {
    use super::{KeyCode, Modifier, ParsedCombo};
    use anyhow::{Context, Result, anyhow};
    use std::process::Command;

    fn run_tool(tool: &str, args: &[&str], hint: &str) -> Result<()> {
        let out = Command::new(tool)
            .args(args)
            .output()
            .with_context(|| format!("failed to run `{tool}` ({hint})"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(anyhow!(
                "`{tool}` failed ({}): {stderr}",
                out.status
            ));
        }
        Ok(())
    }

    fn ydotool_btn_bits(button: &str) -> Result<u8> {
        match button {
            "left" => Ok(0x00),
            "right" => Ok(0x01),
            "middle" => Ok(0x02),
            other => Err(anyhow!("unknown mouse button '{other}'")),
        }
    }

    pub fn mouse_move(dx: i32, dy: i32) -> Result<()> {
        let x = dx.to_string();
        let y = dy.to_string();
        run_tool("ydotool", &["mousemove", "--", &x, &y], "is ydotoold running?")
    }

    pub fn mouse_to(x: i32, y: i32) -> Result<()> {
        let out = Command::new("hyprctl")
            .args(["monitors", "-j"])
            .output()
            .context("failed to run `hyprctl monitors -j` (Hyprland required for mouse_to)")?;
        if !out.status.success() {
            return Err(anyhow!("`hyprctl monitors -j` failed ({})", out.status));
        }
        let monitors: serde_json::Value = serde_json::from_slice(&out.stdout)
            .context("could not parse `hyprctl monitors -j` JSON")?;
        let (px, py) = super::map_hyprland_monitor_coords(&monitors, x, y)?;
        let sx = px.to_string();
        let sy = py.to_string();
        run_tool(
            "hyprctl",
            &["dispatch", "movecursor", &sx, &sy],
            "is Hyprland running?",
        )
    }

    pub fn mouse_click(button: &str) -> Result<()> {
        let code = format!("0x{:02X}", 0xC0 | ydotool_btn_bits(button)?);
        run_tool("ydotool", &["click", &code], "is ydotoold running?")
    }

    pub fn mouse_button(button: &str, down: bool) -> Result<()> {
        let mask = if down { 0x40 } else { 0x80 };
        let code = format!("0x{:02X}", mask | ydotool_btn_bits(button)?);
        run_tool("ydotool", &["click", &code], "is ydotoold running?")
    }

    pub fn mouse_scroll(dy: i32, dx: i32) -> Result<()> {
        let x = dx.to_string();
        let y = dy.to_string();
        run_tool(
            "ydotool",
            &["mousemove", "--wheel", "--", &x, &y],
            "is ydotoold running?",
        )
    }

    pub fn key_type(text: &str) -> Result<()> {
        run_tool("wtype", &["--", text], "install wtype for Wayland keyboard input")
    }

    fn wtype_mod(m: Modifier) -> &'static str {
        match m {
            Modifier::Ctrl => "ctrl",
            Modifier::Alt => "alt",
            Modifier::Shift => "shift",
            Modifier::Super => "logo",
        }
    }

    fn wtype_key(k: KeyCode) -> String {
        match k {
            KeyCode::Letter(c) => c.to_string(),
            KeyCode::Digit(c) => c.to_string(),
            KeyCode::Fn(n) => format!("F{n}"),
            KeyCode::Enter => "Return".into(),
            KeyCode::Escape => "Escape".into(),
            KeyCode::Space => "space".into(),
            KeyCode::Tab => "Tab".into(),
            KeyCode::Backspace => "BackSpace".into(),
            KeyCode::Delete => "Delete".into(),
            KeyCode::Insert => "Insert".into(),
            KeyCode::Home => "Home".into(),
            KeyCode::End => "End".into(),
            KeyCode::PageUp => "Page_Up".into(),
            KeyCode::PageDown => "Page_Down".into(),
            KeyCode::Up => "Up".into(),
            KeyCode::Down => "Down".into(),
            KeyCode::Left => "Left".into(),
            KeyCode::Right => "Right".into(),
            KeyCode::Minus => "minus".into(),
            KeyCode::Equal => "equal".into(),
            KeyCode::Comma => "comma".into(),
            KeyCode::Period => "period".into(),
            KeyCode::Slash => "slash".into(),
            KeyCode::Semicolon => "semicolon".into(),
            KeyCode::BracketLeft => "bracketleft".into(),
            KeyCode::BracketRight => "bracketright".into(),
            KeyCode::PrintScreen => "Print".into(),
            KeyCode::CapsLock => "Caps_Lock".into(),
            KeyCode::Super => "Super_L".into(),
        }
    }

    pub fn key_combo(combo: &ParsedCombo) -> Result<()> {
        let mut args: Vec<String> = Vec::new();
        for &m in &combo.modifiers {
            args.push("-M".into());
            args.push(wtype_mod(m).into());
        }
        args.push("-k".into());
        args.push(wtype_key(combo.key));
        for &m in combo.modifiers.iter().rev() {
            args.push("-m".into());
            args.push(wtype_mod(m).into());
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        run_tool("wtype", &refs, "install wtype for Wayland keyboard input")
    }
}

/// Execute an allowlisted local media key command via OS built-ins.
pub fn execute_media_action(action: MediaAction) -> Result<()> {
    if cfg!(test) {
        return Ok(());
    }
    #[cfg(target_os = "windows")]
    {
        win_input::media(action)
    }

    #[cfg(target_os = "linux")]
    {
        let (cmd, args): (&str, &[&str]) = match action {
            MediaAction::PlayPause => ("playerctl", &["play-pause"]),
            MediaAction::Stop => ("playerctl", &["stop"]),
            MediaAction::Next => ("playerctl", &["next"]),
            MediaAction::Prev => ("playerctl", &["previous"]),
            MediaAction::VolUp => ("wpctl", &["set-volume", "@DEFAULT_AUDIO_SINK@", "5%+"]),
            MediaAction::VolDown => ("wpctl", &["set-volume", "@DEFAULT_AUDIO_SINK@", "5%-"]),
            MediaAction::Mute => ("wpctl", &["set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"]),
        };
        let status = std::process::Command::new(cmd)
            .args(args)
            .status()
            .with_context(|| format!("failed to run `{cmd}` for media action {action:?}"))?;
        if !status.success() {
            return Err(anyhow!("`{cmd}` exited with {status}"));
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    Err(anyhow!("media action {action:?} unsupported on this OS"))
}

/// Execute a bounded virtual touchpad / keyboard action using native OS input APIs.
pub fn execute_input_action(action: &InputAction) -> Result<()> {
    validate_input_action(action)?;
    if cfg!(test) {
        return Ok(());
    }

    #[cfg(target_os = "windows")]
    {
        match action {
            InputAction::MouseMove { dx, dy } => win_input::mouse_move(*dx, *dy),
            InputAction::MouseTo { x, y } => win_input::mouse_to(*x, *y),
            InputAction::MouseClick { button } => win_input::mouse_click(button),
            InputAction::MouseButton { button, down } => win_input::mouse_button(button, *down),
            InputAction::MouseScroll { dy, dx } => win_input::mouse_scroll(*dy, *dx),
            InputAction::KeyType { text } => win_input::key_type(text),
            InputAction::KeyCombo { keys } => {
                let parsed = parse_key_combo(keys)?;
                win_input::key_combo(&parsed)
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        match action {
            InputAction::MouseMove { dx, dy } => linux_input::mouse_move(*dx, *dy),
            InputAction::MouseTo { x, y } => linux_input::mouse_to(*x, *y),
            InputAction::MouseClick { button } => linux_input::mouse_click(button),
            InputAction::MouseButton { button, down } => linux_input::mouse_button(button, *down),
            InputAction::MouseScroll { dy, dx } => linux_input::mouse_scroll(*dy, *dx),
            InputAction::KeyType { text } => linux_input::key_type(text),
            InputAction::KeyCombo { keys } => {
                let parsed = parse_key_combo(keys)?;
                linux_input::key_combo(&parsed)
            }
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    Err(anyhow!("input action unsupported on this OS"))
}

/// Line-buffered parser and held-button tracker for a `koyuki.remote.input` ByteStream.
#[derive(Debug, Default)]
pub struct InputStreamSession {
    pending: Vec<u8>,
    held_buttons: HashSet<String>,
}

impl InputStreamSession {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a chunk from the stream and return every complete, validated `InputAction` in order.
    /// Any oversized or malformed line returns an error so the caller closes the stream.
    pub fn feed(&mut self, chunk: &[u8]) -> Result<Vec<InputAction>> {
        self.pending.extend_from_slice(chunk);
        let mut actions = Vec::new();
        while let Some(pos) = self.pending.iter().position(|&b| b == b'\n') {
            if pos > MAX_INPUT_LINE_BYTES {
                return Err(anyhow!(
                    "input stream line exceeds {MAX_INPUT_LINE_BYTES} bytes"
                ));
            }
            let line: Vec<u8> = self.pending.drain(..=pos).collect();
            let trimmed = std::str::from_utf8(&line[..pos])
                .context("input stream line is not valid UTF-8")?
                .trim();
            if trimmed.is_empty() {
                continue;
            }
            let action: InputAction =
                serde_json::from_str(trimmed).context("malformed InputAction JSON line")?;
            validate_input_action(&action)?;
            if let InputAction::MouseButton { button, down } = &action {
                if *down {
                    self.held_buttons.insert(button.clone());
                } else {
                    self.held_buttons.remove(button);
                }
            }
            actions.push(action);
        }
        if self.pending.len() > MAX_INPUT_LINE_BYTES {
            return Err(anyhow!(
                "input stream line exceeds {MAX_INPUT_LINE_BYTES} bytes without newline"
            ));
        }
        Ok(actions)
    }

    /// Release actions for every mouse button still held when the stream disconnects.
    pub fn drain_release_actions(&mut self) -> Vec<InputAction> {
        let mut buttons: Vec<String> = self.held_buttons.drain().collect();
        buttons.sort();
        buttons
            .into_iter()
            .map(|button| InputAction::MouseButton {
                button,
                down: false,
            })
            .collect()
    }
}

/// Serve a persistent `koyuki.remote.input` touchpad/keyboard ByteStream, always releasing held
/// mouse buttons when the stream ends or fails. Answers `ok` once it listens, and `error: <why>`
/// before it gives up, so that the phone can tell its user.
pub async fn receive_remote_input_stream<S>(notice: StreamOpenNotice, mut ws: S) -> Result<()>
where
    S: futures_util::Stream<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>>
        + futures_util::Sink<WsMessage, Error = tokio_tungstenite::tungstenite::Error>
        + Unpin,
{
    if !crate::config::load_settings().enable_remote_input {
        let err = anyhow!("remote input is disabled on this device");
        refuse_input_stream(&mut ws, &err).await;
        return Err(err);
    }
    ws.send(WsMessage::Binary("ok\n".into())).await?;
    info!(
        from = %notice.from_name,
        node_id = %notice.from_node_id,
        "accepted remote input stream"
    );
    let mut session = InputStreamSession::new();
    let res: Result<()> = async {
        while let Some(frame) = ws.next().await {
            match frame? {
                WsMessage::Binary(bytes) => {
                    if !crate::config::load_settings().enable_remote_input {
                        return Err(anyhow!("remote input is disabled on this device"));
                    }
                    let actions = session.feed(&bytes)?;
                    if !actions.is_empty() {
                        tokio::task::spawn_blocking(move || {
                            for action in &actions {
                                execute_input_action(action)?;
                            }
                            Ok::<_, anyhow::Error>(())
                        })
                        .await??;
                    }
                }
                WsMessage::Close(_) => break,
                _ => {}
            }
        }
        Ok(())
    }
    .await;

    let releases = session.drain_release_actions();
    if !releases.is_empty() {
        let _ = tokio::task::spawn_blocking(move || {
            for action in &releases {
                if let Err(err) = execute_input_action(action) {
                    warn!("failed to release held mouse button on disconnect: {err:#}");
                }
            }
        })
        .await;
    }
    match &res {
        Ok(()) => {
            let _ = ws.close().await;
        }
        Err(err) => refuse_input_stream(&mut ws, err).await,
    }
    res
}

/// Tell the phone why its input stream ends, then end it.
async fn refuse_input_stream<S>(ws: &mut S, err: &anyhow::Error)
where
    S: futures_util::Sink<WsMessage, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    let reason = format!("error: {err:#}").replace('\n', " ");
    let _ = ws.send(WsMessage::Binary(format!("{reason}\n").into())).await;
    let _ = ws.close().await;
}

/// Handle an incoming `koyuki.remote` control message.
pub async fn handle_remote_message(
    client: &IpcClient,
    from_node_id: &str,
    from_name: &str,
    raw: &[u8],
) -> Result<()> {
    let cmd: RemoteCommand = serde_json::from_slice(raw)?;
    match cmd {
        RemoteCommand::ScreenshotRequest {
            request_id,
            reply_channel,
        } => {
            info!(
                from = %from_name,
                node_id = %from_node_id,
                request_id = %request_id,
                reply_channel = %reply_channel,
                "capturing remote screenshot"
            );
            let png = tokio::task::spawn_blocking(capture_screen_png).await??;
            let meta = serde_json::to_vec(&ScreenshotMeta {
                kind: "screenshot".into(),
                request_id: request_id.clone(),
                format: "png".into(),
                size: png.len() as u64,
            })?;
            let mut ws = client
                .open_stream(from_node_id, &reply_channel, &meta)
                .await?;
            for chunk in png.chunks(CHUNK_SIZE) {
                ws.send(WsMessage::Binary(chunk.to_vec().into())).await?;
            }
            let _ = ws.close(None).await;
            info!(
                to = %from_name,
                node_id = %from_node_id,
                request_id = %request_id,
                bytes = png.len(),
                "sent remote screenshot"
            );
        }
        RemoteCommand::Media { action } => {
            info!(
                from = %from_name,
                node_id = %from_node_id,
                action = ?action,
                "executing remote media action"
            );
            tokio::task::spawn_blocking(move || execute_media_action(action)).await??;
        }
        RemoteCommand::MediaStatusRequest {
            request_id,
            reply_channel,
        } => {
            let status = tokio::task::spawn_blocking(collect_now_playing)
                .await
                .unwrap_or_default();
            let body = serde_json::to_vec(&status)?;
            let mut ws = client.open_stream(from_node_id, &reply_channel, &[]).await?;
            ws.send(WsMessage::Binary(body.into())).await?;
            let _ = ws.close(None).await;
            info!(
                to = %from_name,
                request_id = %request_id,
                active = status.active,
                "sent now playing status"
            );
        }
        RemoteCommand::VolumeRequest {
            request_id: _,
            reply_channel,
        } => {
            let status = tokio::task::spawn_blocking(crate::volume::get).await??;
            let mut ws = client.open_stream(from_node_id, &reply_channel, &[]).await?;
            ws.send(WsMessage::Binary(serde_json::to_vec(&status)?.into()))
                .await?;
            let _ = ws.close(None).await;
        }
        RemoteCommand::VolumeSet { level } => {
            tokio::task::spawn_blocking(move || crate::volume::set(level)).await??;
        }
        RemoteCommand::Input { action } => {
            if !crate::config::load_settings().enable_remote_input {
                return Err(anyhow!("remote input is disabled in bridge.toml"));
            }
            info!(
                from = %from_name,
                node_id = %from_node_id,
                "executing remote input action"
            );
            tokio::task::spawn_blocking(move || execute_input_action(&action)).await??;
        }
        RemoteCommand::PeekRequest {
            request_id,
            reply_channel,
            frames,
            interval_ms,
        } => {
            let count = frames.clamp(1, 30);
            let wait = Duration::from_millis(interval_ms.clamp(250, 5000));
            info!(
                from = %from_name,
                node_id = %from_node_id,
                request_id = %request_id,
                frames = count,
                interval_ms = wait.as_millis() as u64,
                "starting live screen peek (delta-skip enabled)"
            );
            let mut ws = client.open_stream(from_node_id, &reply_channel, &[]).await?;
            let mut last_hash: Option<u64> = None;
            for _ in 0..count {
                let png = tokio::task::spawn_blocking(capture_screen_png).await??;
                let mut h = DefaultHasher::new();
                png.hash(&mut h);
                let hash = h.finish();
                let frame = if last_hash == Some(hash) {
                    // Unchanged frame: send 4-byte zero-length heartbeat instead of full PNG.
                    0u32.to_be_bytes().to_vec()
                } else {
                    last_hash = Some(hash);
                    let mut buf = Vec::with_capacity(4 + png.len());
                    buf.extend_from_slice(&(png.len() as u32).to_be_bytes());
                    buf.extend_from_slice(&png);
                    buf
                };
                if ws.send(WsMessage::Binary(frame.into())).await.is_err() {
                    break;
                }
                tokio::time::sleep(wait).await;
            }
            let _ = ws.close(None).await;
        }
    }
    Ok(())
}

/// Request a bounded live screen peek stream and keep writing the latest frame to `out_dir/peek-latest.png`.
pub async fn request_screen_peek(
    client: &IpcClient,
    peer: &str,
    frames: u32,
    interval_ms: u64,
    out_dir: &Path,
) -> Result<u32> {
    let request_id = new_request_id();
    let reply_channel = reply_channel_for(&request_id);
    let req_bytes = serde_json::to_vec(&RemoteCommand::PeekRequest {
        request_id: request_id.clone(),
        reply_channel: reply_channel.clone(),
        frames,
        interval_ms,
    })?;
    let ac = client.clone();
    let ch = reply_channel.clone();
    let accept_task = crate::ipc::AbortOnDrop(tokio::spawn(async move { ac.accept_stream(&ch).await }));
    tokio::time::sleep(Duration::from_millis(80)).await;
    client.send_message(peer, CHANNEL_REMOTE, req_bytes).await?;

    let (_notice, mut ws) = tokio::time::timeout(Duration::from_secs(15), accept_task)
        .await
        .context("timed out waiting for screen peek stream")???;
    fs::create_dir_all(out_dir).await?;
    let target = out_dir.join("peek-latest.png");
    let part = out_dir.join("peek-latest.png.part");

    let mut pending = Vec::<u8>::new();
    let mut received = 0u32;
    while let Some(frame) = ws.next().await {
        match frame? {
            WsMessage::Binary(b) => {
                pending.extend_from_slice(&b);
                while pending.len() >= 4 {
                    let len = u32::from_be_bytes([pending[0], pending[1], pending[2], pending[3]]) as usize;
                    if len == 0 {
                        pending.drain(..4);
                        received += 1;
                        info!(request_id = %request_id, frame = received, "peek frame unchanged (skipped)");
                        continue;
                    }
                    if pending.len() < 4 + len {
                        break;
                    }
                    let png = pending.drain(..4 + len).skip(4).collect::<Vec<u8>>();
                    fs::write(&part, &png).await?;
                    fs::rename(&part, &target).await?;
                    received += 1;
                    info!(request_id = %request_id, frame = received, bytes = png.len(), "saved peek frame");
                }
            }
            WsMessage::Close(_) => break,
            _ => {}
        }
    }
    Ok(received)
}

/// Request a screenshot from `peer` on a unique reply channel so concurrent requests never collide.
pub async fn request_screenshot(client: &IpcClient, peer: &str, out_path: &Path) -> Result<u64> {
    let request_id = new_request_id();
    let reply_channel = reply_channel_for(&request_id);
    let req_bytes = serde_json::to_vec(&RemoteCommand::ScreenshotRequest {
        request_id: request_id.clone(),
        reply_channel: reply_channel.clone(),
    })?;

    let accept_client = client.clone();
    let accept_channel = reply_channel.clone();
    let accept_task = crate::ipc::AbortOnDrop(tokio::spawn(async move { accept_client.accept_stream(&accept_channel).await }));
    // Give `accept_stream` a moment to register the unique channel on `koyukid`.
    tokio::time::sleep(Duration::from_millis(80)).await;
    client
        .send_message(peer, CHANNEL_REMOTE, req_bytes)
        .await
        .context("failed to send screenshot_request")?;

    let (notice, mut ws) = tokio::time::timeout(Duration::from_secs(15), accept_task)
        .await
        .context("timed out waiting for screenshot stream")???;

    if let Ok(meta_bytes) = STANDARD.decode(&notice.meta_b64)
        && let Ok(meta) = serde_json::from_slice::<ScreenshotMeta>(&meta_bytes)
        && meta.request_id != request_id
    {
        return Err(anyhow!(
            "unexpected screenshot request_id: got {}, expected {request_id}",
            meta.request_id
        ));
    }

    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).await?;
    }
    let part = out_path.with_extension("png.part");
    let mut file = fs::File::create(&part).await?;
    let mut total = 0u64;
    let res: Result<()> = async {
        while let Some(frame) = ws.next().await {
            match frame? {
                WsMessage::Binary(bytes) => {
                    file.write_all(&bytes).await?;
                    total += bytes.len() as u64;
                }
                WsMessage::Close(_) => break,
                _ => {}
            }
        }
        file.flush().await?;
        drop(file);
        Ok(())
    }
    .await;
    if let Err(err) = res {
        let _ = fs::remove_file(&part).await;
        return Err(err);
    }
    fs::rename(&part, out_path).await?;
    info!(
        from = %notice.from_name,
        node_id = %notice.from_node_id,
        request_id = %request_id,
        path = %out_path.display(),
        bytes = total,
        "saved remote screenshot"
    );
    Ok(total)
}

/// Collect what is currently playing on this PC/laptop (Windows SMTC or Linux MPRIS `playerctl`).
pub fn collect_now_playing() -> NowPlaying {
    if cfg!(test) {
        return NowPlaying::default();
    }
    #[cfg(target_os = "windows")]
    {
        collect_now_playing_windows().unwrap_or_default()
    }
    #[cfg(target_os = "linux")]
    {
        collect_now_playing_linux().unwrap_or_default()
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        NowPlaying::default()
    }
}

#[cfg(target_os = "windows")]
fn collect_now_playing_windows() -> Result<NowPlaying> {
    use windows::Media::Control::{
        GlobalSystemMediaTransportControlsSessionManager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus,
    };
    use windows::Storage::Streams::{Buffer, InputStreamOptions};

    let mgr = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()?.join()?;
    let session = match mgr.GetCurrentSession() {
        Ok(s) => s,
        Err(_) => return Ok(NowPlaying::default()),
    };

    let playback = session.GetPlaybackInfo()?;
    let status = playback.PlaybackStatus()?;
    let playing = status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;
    let paused = status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused;
    if !playing && !paused {
        return Ok(NowPlaying::default());
    }

    let props = session.TryGetMediaPropertiesAsync()?.join()?;
    let title = props.Title().map(|s| s.to_string()).unwrap_or_default();
    let artist = props.Artist().map(|s| s.to_string()).unwrap_or_default();
    let album = props.AlbumTitle().map(|s| s.to_string()).unwrap_or_default();

    let raw_app = session
        .SourceAppUserModelId()
        .map(|s| s.to_string())
        .unwrap_or_default();
    let app = raw_app
        .split('!')
        .next()
        .unwrap_or(&raw_app)
        .rsplit('\\')
        .next()
        .unwrap_or(&raw_app)
        .trim_end_matches(".exe")
        .to_string();

    let (position_ms, duration_ms) = session
        .GetTimelineProperties()
        .map(|t| {
            let pos = (t.Position().map(|d| d.Duration).unwrap_or(0).max(0) / 10_000) as u64;
            let end = (t.EndTime().map(|d| d.Duration).unwrap_or(0).max(0) / 10_000) as u64;
            (pos, end)
        })
        .unwrap_or((0, 0));

    let artwork_b64 = props
        .Thumbnail()
        .ok()
        .and_then(|thumb_ref| {
            let stream = thumb_ref.OpenReadAsync().ok()?.join().ok()?;
            let size = stream.Size().ok()?.min(2 * 1024 * 1024) as u32;
            if size == 0 {
                return None;
            }
            let buf = Buffer::Create(size).ok()?;
            let filled = stream
                .ReadAsync(&buf, size, InputStreamOptions::ReadAhead)
                .ok()?
                .join()
                .ok()?;
            let len = filled.Length().ok()? as usize;
            if len == 0 {
                return None;
            }
            let reader = windows::Storage::Streams::DataReader::FromBuffer(&filled).ok()?;
            let mut raw = vec![0u8; len];
            reader.ReadBytes(&mut raw).ok()?;
            encode_art_jpeg_b64(&raw)
        })
        .unwrap_or_default();

    Ok(NowPlaying {
        active: !title.is_empty() || !artist.is_empty(),
        playing,
        title,
        artist,
        album,
        app,
        position_ms,
        duration_ms,
        artwork_b64,
    })
}

#[cfg(target_os = "linux")]
fn collect_now_playing_linux() -> Result<NowPlaying> {
    let status_out = std::process::Command::new("playerctl")
        .arg("status")
        .output()?;
    if !status_out.status.success() {
        return Ok(NowPlaying::default());
    }
    let st = String::from_utf8_lossy(&status_out.stdout).trim().to_string();
    let playing = st.eq_ignore_ascii_case("playing");
    let paused = st.eq_ignore_ascii_case("paused");
    if !playing && !paused {
        return Ok(NowPlaying::default());
    }
    let meta_out = std::process::Command::new("playerctl")
        .args([
            "metadata",
            "--format",
            "{{title}}\t{{artist}}\t{{album}}\t{{playerName}}\t{{mpris:length}}\t{{position}}\t{{mpris:artUrl}}",
        ])
        .output()?;
    if !meta_out.status.success() {
        return Ok(NowPlaying::default());
    }
    let line = String::from_utf8_lossy(&meta_out.stdout);
    let cols: Vec<&str> = line.trim_end_matches('\n').split('\t').collect();
    let title = cols.first().copied().unwrap_or("").trim().to_string();
    let artist = cols.get(1).copied().unwrap_or("").trim().to_string();
    let album = cols.get(2).copied().unwrap_or("").trim().to_string();
    let app = cols.get(3).copied().unwrap_or("").trim().to_string();
    let duration_ms = cols
        .get(4)
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|us| us / 1000)
        .unwrap_or(0);
    let position_ms = cols
        .get(5)
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|us| us / 1000)
        .unwrap_or(0);
    let art_url = cols.get(6).copied().unwrap_or("").trim();
    let artwork_b64 = art_url
        .strip_prefix("file://")
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|raw| encode_art_jpeg_b64(&raw))
        .unwrap_or_default();

    Ok(NowPlaying {
        active: !title.is_empty() || !artist.is_empty(),
        playing,
        title,
        artist,
        album,
        app,
        position_ms,
        duration_ms,
        artwork_b64,
    })
}

fn encode_art_jpeg_b64(raw: &[u8]) -> Option<String> {
    let img = image::load_from_memory(raw).ok()?.thumbnail(160, 160);
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 78)
        .encode_image(&img.to_rgb8())
        .ok()?;
    Some(STANDARD.encode(&jpeg))
}

/// Request live Now Playing media metadata from `peer`.
pub async fn request_now_playing(client: &IpcClient, peer: &str) -> Result<NowPlaying> {
    let request_id = new_request_id();
    let reply_channel = reply_channel_for(&request_id);
    let req_bytes = serde_json::to_vec(&RemoteCommand::MediaStatusRequest {
        request_id,
        reply_channel: reply_channel.clone(),
    })?;
    let ac = client.clone();
    let ch = reply_channel.clone();
    let accept_task = crate::ipc::AbortOnDrop(tokio::spawn(async move { ac.accept_stream(&ch).await }));
    tokio::time::sleep(Duration::from_millis(80)).await;
    client.send_message(peer, CHANNEL_REMOTE, req_bytes).await?;

    let (_notice, mut ws) = tokio::time::timeout(Duration::from_secs(8), accept_task)
        .await
        .context("timed out waiting for now playing status")???;
    let mut buf = Vec::new();
    while let Some(frame) = ws.next().await {
        match frame? {
            WsMessage::Binary(b) => buf.extend_from_slice(&b),
            WsMessage::Close(_) => break,
            _ => {}
        }
    }
    if buf.is_empty() {
        return Ok(NowPlaying::default());
    }
    Ok(serde_json::from_slice(&buf)?)
}

/// The focused (or first) monitor in the answer of `hyprctl monitors -j`.
fn focused_monitor(monitors_json: &serde_json::Value) -> Option<&serde_json::Value> {
    let list = monitors_json.as_array()?;
    list.iter()
        .find(|m| m["focused"].as_bool() == Some(true))
        .or_else(|| list.first())
}

/// Name of the monitor that `mouse_to` acts on, so that screen sharing shows the same one.
#[cfg(target_os = "linux")]
pub fn focused_hyprland_monitor_name() -> Option<String> {
    let out = std::process::Command::new("hyprctl")
        .args(["monitors", "-j"])
        .output()
        .ok()?;
    let monitors: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    Some(focused_monitor(&monitors)?["name"].as_str()?.to_string())
}

/// Map normalized `0..=65535` coordinates onto the focused (or first) Hyprland monitor's logical pixels.
pub fn map_hyprland_monitor_coords(
    monitors_json: &serde_json::Value,
    x: i32,
    y: i32,
) -> Result<(i32, i32)> {
    let mon = focused_monitor(monitors_json)
        .ok_or_else(|| anyhow!("no monitors reported by `hyprctl monitors -j`"))?;
    let origin_x = mon["x"].as_f64().unwrap_or(0.0);
    let origin_y = mon["y"].as_f64().unwrap_or(0.0);
    let width = mon["width"].as_f64().unwrap_or(0.0);
    let height = mon["height"].as_f64().unwrap_or(0.0);
    let scale = mon["scale"].as_f64().unwrap_or(1.0).max(0.1);
    if width <= 0.0 || height <= 0.0 {
        return Err(anyhow!("monitor has invalid dimensions"));
    }
    let logical_w = width / scale;
    let logical_h = height / scale;
    let px = (origin_x + (x as f64 / MAX_MOUSE_TO as f64) * logical_w).round() as i32;
    let py = (origin_y + (y as f64 / MAX_MOUSE_TO as f64) * logical_h).round() as i32;
    Ok((px, py))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_command_roundtrip_defaults_reply_channel() {
        let raw = br#"{"type":"screenshot_request","request_id":"shot-1"}"#;
        let parsed: RemoteCommand = serde_json::from_slice(raw).unwrap();
        assert_eq!(
            parsed,
            RemoteCommand::ScreenshotRequest {
                request_id: "shot-1".into(),
                reply_channel: "koyuki.remote".into(),
            }
        );
    }

    #[test]
    fn unique_reply_channels_avoid_collision() {
        let a = new_request_id();
        let b = new_request_id();
        assert_ne!(a, b);
        assert_ne!(reply_channel_for(&a), reply_channel_for(&b));
        assert!(reply_channel_for(&a).len() <= 128);
    }

    #[test]
    fn media_command_roundtrip() {
        let raw = br#"{"type":"media","action":"play_pause"}"#;
        let parsed: RemoteCommand = serde_json::from_slice(raw).unwrap();
        assert_eq!(
            parsed,
            RemoteCommand::Media {
                action: MediaAction::PlayPause
            }
        );
    }

    #[test]
    fn parse_key_combo_supports_arbitrary_valid_combos_and_rejects_unknown() {
        let c = parse_key_combo("Ctrl+Shift+T").unwrap();
        assert_eq!(c.modifiers, vec![Modifier::Ctrl, Modifier::Shift]);
        assert_eq!(c.key, KeyCode::Letter('t'));

        let f4 = parse_key_combo("alt+f4").unwrap();
        assert_eq!(f4.modifiers, vec![Modifier::Alt]);
        assert_eq!(f4.key, KeyCode::Fn(4));

        let sup = parse_key_combo("super").unwrap();
        assert!(sup.modifiers.is_empty());
        assert_eq!(sup.key, KeyCode::Super);

        assert!(parse_key_combo("").is_err());
        assert!(parse_key_combo("ctrl+alt").is_err());
        assert!(parse_key_combo("ctrl+a+b").is_err());
        assert!(parse_key_combo("ctrl+magic_key").is_err());
    }

    #[test]
    fn input_stream_session_handles_partial_chunks_bounds_and_drag_release() {
        let mut s = InputStreamSession::new();
        // Split one JSON line across two chunks, plus a drag start.
        let part1 = br#"{"kind":"mouse_move","dx":12,"#;
        let part2 = b"\"dy\":-4}\n{\"kind\":\"mouse_button\",\"button\":\"left\",\"down\":true}\n";
        assert!(s.feed(part1).unwrap().is_empty());
        let acts = s.feed(part2).unwrap();
        assert_eq!(
            acts,
            vec![
                InputAction::MouseMove { dx: 12, dy: -4 },
                InputAction::MouseButton {
                    button: "left".into(),
                    down: true,
                },
            ]
        );
        // Disconnect while dragging must release left button.
        assert_eq!(
            s.drain_release_actions(),
            vec![InputAction::MouseButton {
                button: "left".into(),
                down: false,
            }]
        );
        assert!(s.drain_release_actions().is_empty());

        // Out-of-range delta or malformed JSON fails the stream.
        let mut bad = InputStreamSession::new();
        assert!(bad.feed(b"{\"kind\":\"mouse_move\",\"dx\":9999,\"dy\":0}\n").is_err());
        let mut bad_json = InputStreamSession::new();
        assert!(bad_json.feed(b"not-json\n").is_err());
        let mut too_long = InputStreamSession::new();
        assert!(too_long.feed(&vec![b'a'; MAX_INPUT_LINE_BYTES + 10]).is_err());
    }

    #[test]
    fn mouse_to_validates_bounds_and_maps_hyprland_scale() {
        assert!(validate_input_action(&InputAction::MouseTo { x: 0, y: 0 }).is_ok());
        assert!(validate_input_action(&InputAction::MouseTo { x: 65535, y: 65535 }).is_ok());
        assert!(validate_input_action(&InputAction::MouseTo { x: -1, y: 100 }).is_err());
        assert!(validate_input_action(&InputAction::MouseTo { x: 100, y: 65536 }).is_err());

        let monitors = serde_json::json!([
            {"id": 0, "x": 0, "y": 0, "width": 2560, "height": 1440, "scale": 1.25, "focused": true}
        ]);
        // Logical size is 2048 x 1152.
        assert_eq!(map_hyprland_monitor_coords(&monitors, 0, 0).unwrap(), (0, 0));
        assert_eq!(map_hyprland_monitor_coords(&monitors, 65535, 65535).unwrap(), (2048, 1152));
        let mid = map_hyprland_monitor_coords(&monitors, 32768, 32768).unwrap();
        assert!((mid.0 - 1024).abs() <= 1 && (mid.1 - 576).abs() <= 1);
    }
}
