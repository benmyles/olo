//! Key, mouse, paste, focus, and color-scheme encoding via `libghostty-vt`.

use std::{ffi::c_void, mem, ptr};

use crate::{
    error::{VtError, check},
    ffi,
    terminal::GhosttyTerminal,
};

/// Keyboard modifiers bitmask matching `GHOSTTY_MODS_*`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyMods(pub u16);

impl KeyMods {
    pub const NONE: Self = Self(0);
    pub const SHIFT: u16 = 1 << 0;
    pub const CTRL: u16 = 1 << 1;
    pub const ALT: u16 = 1 << 2;
    pub const SUPER: u16 = 1 << 3;
    pub const CAPS_LOCK: u16 = 1 << 4;
    pub const NUM_LOCK: u16 = 1 << 5;
}

/// Mouse button identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Four,
    Five,
}

impl MouseButton {
    fn to_ffi(self) -> ffi::GhosttyMouseButton {
        match self {
            Self::Left => ffi::GHOSTTY_MOUSE_BUTTON_LEFT,
            Self::Right => ffi::GHOSTTY_MOUSE_BUTTON_RIGHT,
            Self::Middle => ffi::GHOSTTY_MOUSE_BUTTON_MIDDLE,
            Self::Four => ffi::GHOSTTY_MOUSE_BUTTON_FOUR,
            Self::Five => ffi::GHOSTTY_MOUSE_BUTTON_FIVE,
        }
    }
}

/// Mouse event action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Motion,
}

impl MouseAction {
    fn to_ffi(self) -> ffi::GhosttyMouseAction {
        match self {
            Self::Press => ffi::GHOSTTY_MOUSE_ACTION_PRESS,
            Self::Release => ffi::GHOSTTY_MOUSE_ACTION_RELEASE,
            Self::Motion => ffi::GHOSTTY_MOUSE_ACTION_MOTION,
        }
    }
}

/// Geometry used by [`MouseEncoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseGeometry {
    pub screen_width: u32,
    pub screen_height: u32,
    pub cell_width: u32,
    pub cell_height: u32,
    pub padding_top: u32,
    pub padding_bottom: u32,
    pub padding_right: u32,
    pub padding_left: u32,
}

/// Reusable Ghostty mouse encoder.
pub struct MouseEncoder {
    encoder: ffi::GhosttyMouseEncoder,
    event: ffi::GhosttyMouseEvent,
}

// SAFETY: both native handles are uniquely owned, have no thread affinity and are never shared.
unsafe impl Send for MouseEncoder {}

impl MouseEncoder {
    pub fn new() -> Result<Self, VtError> {
        crate::sys::init()?;
        let mut encoder: ffi::GhosttyMouseEncoder = ptr::null_mut();
        // SAFETY: The default allocator is permitted and encoder is a writable output slot.
        check(unsafe { ffi::ghostty_mouse_encoder_new(ptr::null(), &mut encoder) })?;
        let mut event: ffi::GhosttyMouseEvent = ptr::null_mut();
        // SAFETY: The event output is distinct from the live encoder and receives ownership on success.
        if let Err(e) = check(unsafe { ffi::ghostty_mouse_event_new(ptr::null(), &mut event) }) {
            // SAFETY: Construction failed after allocating the encoder, whose sole owner is still this function.
            unsafe { ffi::ghostty_mouse_encoder_free(encoder) };
            return Err(e);
        }
        let owned = Self { encoder, event };
        if encoder.is_null() || event.is_null() {
            return Err(VtError::InvalidValue);
        }
        Ok(owned)
    }

    pub fn sync_from_terminal(&mut self, term: &GhosttyTerminal) -> Result<(), VtError> {
        let _access = term.lock();
        // SAFETY: The terminal lock covers the copy; the encoder retains only its tracking settings.
        check(unsafe { ffi::ghostty_mouse_encoder_set_from_terminal(self.encoder, term.raw()) })
    }

    pub fn set_geometry(&mut self, g: MouseGeometry) -> Result<(), VtError> {
        if g.padding_left.saturating_add(g.padding_right) >= g.screen_width.max(1) || g.padding_top.saturating_add(g.padding_bottom) >= g.screen_height.max(1) {
            return Err(VtError::InvalidValue);
        }
        let size = ffi::GhosttyMouseEncoderSize {
            size: mem::size_of::<ffi::GhosttyMouseEncoderSize>(),
            screen_width: g.screen_width.max(1),
            screen_height: g.screen_height.max(1),
            cell_width: g.cell_width.max(1),
            cell_height: g.cell_height.max(1),
            padding_top: g.padding_top,
            padding_bottom: g.padding_bottom,
            padding_right: g.padding_right,
            padding_left: g.padding_left,
        };
        // SAFETY: SIZE copies an initialized, size-tagged geometry with nonzero cells.
        check(unsafe { ffi::ghostty_mouse_encoder_set(self.encoder, ffi::GHOSTTY_MOUSE_ENCODER_OPT_SIZE, ptr::from_ref(&size).cast::<c_void>()) })
    }

    pub fn set_any_button_pressed(&mut self, pressed: bool) -> Result<(), VtError> {
        // SAFETY: The option copies one C bool from a live Rust bool.
        check(unsafe { ffi::ghostty_mouse_encoder_set(self.encoder, ffi::GHOSTTY_MOUSE_ENCODER_OPT_ANY_BUTTON_PRESSED, (&pressed as *const bool).cast::<c_void>()) })
    }

    pub fn encode(&mut self, action: MouseAction, button: Option<MouseButton>, mods: KeyMods, x_px: f32, y_px: f32) -> Result<Vec<u8>, VtError> {
        if !x_px.is_finite() || !y_px.is_finite() || x_px.abs() >= i32::MAX as f32 || y_px.abs() >= i32::MAX as f32 {
            return Err(VtError::InvalidValue);
        }
        // SAFETY: The event is uniquely owned; action and button are known tags and the position is finite.
        unsafe {
            check(ffi::ghostty_mouse_event_set_action(self.event, action.to_ffi()))?;
            match button {
                Some(b) => check(ffi::ghostty_mouse_event_set_button(self.event, b.to_ffi()))?,
                None => check(ffi::ghostty_mouse_event_clear_button(self.event))?,
            }
            check(ffi::ghostty_mouse_event_set_mods(self.event, mods.0))?;
            check(ffi::ghostty_mouse_event_set_position(self.event, ffi::GhosttyMousePosition { x: x_px, y: y_px }))?;
        }
        let mut buf = [0u8; 128];
        let mut written = 0usize;
        // SAFETY: Both handles are live and the byte buffer and length output are separate writable objects.
        let res = unsafe { ffi::ghostty_mouse_encoder_encode(self.encoder, self.event, buf.as_mut_ptr(), buf.len(), &mut written) };
        if res == ffi::GHOSTTY_OUT_OF_SPACE {
            if written > 4096 {
                return Err(VtError::LimitExceeded);
            }
            let mut dyn_buf = vec![0u8; written];
            // SAFETY: Both handles are live and the byte buffer and length output are separate writable objects.
            check(unsafe { ffi::ghostty_mouse_encoder_encode(self.encoder, self.event, dyn_buf.as_mut_ptr(), dyn_buf.len(), &mut written) })?;
            if written > dyn_buf.len() {
                return Err(VtError::InvalidValue);
            }
            dyn_buf.truncate(written);
            return Ok(dyn_buf);
        }
        check(res)?;
        Ok(buf.get(..written).ok_or(VtError::InvalidValue)?.to_vec())
    }
}

impl Drop for MouseEncoder {
    fn drop(&mut self) {
        // SAFETY: These are the two uniquely owned handles returned by successful constructors.
        unsafe {
            if !self.event.is_null() {
                ffi::ghostty_mouse_event_free(self.event);
            }
            if !self.encoder.is_null() {
                ffi::ghostty_mouse_encoder_free(self.encoder);
            }
        }
    }
}

/// Check whether `text` is safe to paste without risking command injection.
pub fn paste_is_safe(text: &str) -> bool {
    let _ = crate::sys::init();
    // SAFETY: Paste safety reads precisely text.len() initialized bytes, including embedded NULs.
    unsafe { ffi::ghostty_paste_is_safe(text.as_ptr().cast(), text.len()) }
}

/// A key as a terminal's program asked to be told it: libghostty's own encoder, set from
/// the terminal as it stands (the kitty keyboard protocol and the flags the program pushed,
/// the cursor and keypad modes, Alt's prefix), so it says what xterm's legacy bytes can't:
/// Ctrl+Enter is `CSI 13;5u` to a program that pushed the protocol's flags, and a Return to
/// one that didn't.
///
/// For the terminal a program's PTY belongs to, which knows the flags as they are now (an
/// Agent Armada host's, `olo-armada-pty`): never a mirror of it a frame behind.
pub struct KeyEncoder {
    encoder: ffi::GhosttyKeyEncoder,
    event: ffi::GhosttyKeyEvent,
}

// SAFETY: both native handles are uniquely owned, have no thread affinity and are never shared.
unsafe impl Send for KeyEncoder {}

/// A key pressed, for [`KeyEncoder::encode`]: its name as Olo's terminals name keys
/// (`olo_kit::term_keys`: "enter", "tab", "backspace", "escape", "space", "up", "pageup",
/// "f5", "a", "7", "-", …, a symbol by its unshifted key), its modifiers, the text it
/// types (empty for one that types none: Ctrl+Enter), and whether it is held down
/// (repeated).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyPress<'a> {
    pub name: &'a str,
    pub mods: KeyMods,
    pub text: &'a str,
    pub repeat: bool,
}

/// The libghostty key a key of Olo's terminals' names is: none for one it doesn't know.
fn ghostty_key(name: &str) -> Option<ffi::GhosttyKey> {
    let from = |first: ffi::GhosttyKey, n: u32| Some(first + n);
    Some(match name {
        "enter" => ffi::GHOSTTY_KEY_ENTER,
        "tab" => ffi::GHOSTTY_KEY_TAB,
        "backspace" => ffi::GHOSTTY_KEY_BACKSPACE,
        "escape" => ffi::GHOSTTY_KEY_ESCAPE,
        "space" => ffi::GHOSTTY_KEY_SPACE,
        "up" => ffi::GHOSTTY_KEY_ARROW_UP,
        "down" => ffi::GHOSTTY_KEY_ARROW_DOWN,
        "left" => ffi::GHOSTTY_KEY_ARROW_LEFT,
        "right" => ffi::GHOSTTY_KEY_ARROW_RIGHT,
        "home" => ffi::GHOSTTY_KEY_HOME,
        "end" => ffi::GHOSTTY_KEY_END,
        "pageup" => ffi::GHOSTTY_KEY_PAGE_UP,
        "pagedown" => ffi::GHOSTTY_KEY_PAGE_DOWN,
        "insert" => ffi::GHOSTTY_KEY_INSERT,
        "delete" => ffi::GHOSTTY_KEY_DELETE,
        "`" => ffi::GHOSTTY_KEY_BACKQUOTE,
        "\\" => ffi::GHOSTTY_KEY_BACKSLASH,
        "[" => ffi::GHOSTTY_KEY_BRACKET_LEFT,
        "]" => ffi::GHOSTTY_KEY_BRACKET_RIGHT,
        "," => ffi::GHOSTTY_KEY_COMMA,
        "=" => ffi::GHOSTTY_KEY_EQUAL,
        "-" => ffi::GHOSTTY_KEY_MINUS,
        "." => ffi::GHOSTTY_KEY_PERIOD,
        "'" => ffi::GHOSTTY_KEY_QUOTE,
        ";" => ffi::GHOSTTY_KEY_SEMICOLON,
        "/" => ffi::GHOSTTY_KEY_SLASH,
        f if f.len() > 1 && f.starts_with('f') => {
            let n: u32 = f[1..].parse().ok().filter(|n| (1..=12).contains(n))?;
            return from(ffi::GHOSTTY_KEY_F1, n - 1);
        }
        one => {
            let mut chars = one.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            return match c {
                'a'..='z' => from(ffi::GHOSTTY_KEY_A, c as u32 - 'a' as u32),
                '0'..='9' => from(ffi::GHOSTTY_KEY_DIGIT_0, c as u32 - '0' as u32),
                _ => None,
            };
        }
    })
}

impl KeyEncoder {
    pub fn new() -> Result<Self, VtError> {
        crate::sys::init()?;
        let mut encoder: ffi::GhosttyKeyEncoder = ptr::null_mut();
        // SAFETY: The default allocator is permitted and encoder is a writable output slot.
        check(unsafe { ffi::ghostty_key_encoder_new(ptr::null(), &mut encoder) })?;
        let mut event: ffi::GhosttyKeyEvent = ptr::null_mut();
        // SAFETY: The event output is distinct from the live encoder and receives ownership on success.
        if let Err(e) = check(unsafe { ffi::ghostty_key_event_new(ptr::null(), &mut event) }) {
            // SAFETY: Construction failed after allocating the encoder, whose sole owner is still this function.
            unsafe { ffi::ghostty_key_encoder_free(encoder) };
            return Err(e);
        }
        let owned = Self { encoder, event };
        if encoder.is_null() || event.is_null() {
            return Err(VtError::InvalidValue);
        }
        Ok(owned)
    }

    /// Whether a key of this name is one the encoder knows.
    pub fn knows(name: &str) -> bool {
        ghostty_key(name).is_some()
    }

    /// The encoder set as `term` stands now: its kitty keyboard flags, its cursor and keypad
    /// modes. The flags it was set with.
    pub fn set_from_terminal(&mut self, term: &GhosttyTerminal) -> Result<u8, VtError> {
        {
            let _access = term.lock();
            // SAFETY: The terminal lock covers the copy; the encoder keeps only its own options.
            check(unsafe { ffi::ghostty_key_encoder_set_from_terminal(self.encoder, term.raw()) })?;
        }
        Ok(term.kitty_keyboard_flags())
    }

    /// The bytes for `key` as the encoder was last set: none for a key it doesn't know
    /// (the caller's own bytes then stand).
    pub fn encode(&mut self, key: KeyPress) -> Result<Option<Vec<u8>>, VtError> {
        let Some(code) = ghostty_key(key.name) else { return Ok(None) };
        let unshifted = match key.name {
            "space" => ' ' as u32,
            one if one.chars().count() == 1 => one.chars().next().map_or(0, |c| c as u32),
            _ => 0,
        };
        let action = if key.repeat { ffi::GHOSTTY_KEY_ACTION_REPEAT } else { ffi::GHOSTTY_KEY_ACTION_PRESS };
        // SAFETY: The event is uniquely owned; the key and action are known tags. Its text is
        // borrowed from `key.text` for this call alone and taken off before it returns.
        let res = unsafe {
            check(ffi::ghostty_key_event_set_key(self.event, code))?;
            check(ffi::ghostty_key_event_set_action(self.event, action))?;
            check(ffi::ghostty_key_event_set_mods(self.event, key.mods.0))?;
            check(ffi::ghostty_key_event_set_consumed_mods(self.event, 0))?;
            check(ffi::ghostty_key_event_set_unshifted_codepoint(self.event, unshifted))?;
            check(ffi::ghostty_key_event_set_utf8(self.event, ffi::GhosttyString { ptr: key.text.as_ptr(), len: key.text.len() }))?;
            let mut buf = [0u8; 128];
            let mut written = 0usize;
            let res = ffi::ghostty_key_encoder_encode(self.encoder, self.event, buf.as_mut_ptr(), buf.len(), &mut written);
            ffi::ghostty_key_event_set_utf8(self.event, ffi::GhosttyString { ptr: ptr::null(), len: 0 });
            check(res).and_then(|()| buf.get(..written).map(<[u8]>::to_vec).ok_or(VtError::InvalidValue))
        };
        // (A key's sequence is a few bytes; one longer than the buffer is none this encoder
        // makes, and the caller's own bytes stand.)
        res.map(Some)
    }
}

impl Drop for KeyEncoder {
    fn drop(&mut self) {
        // SAFETY: These are the two uniquely owned handles returned by successful constructors.
        unsafe {
            if !self.event.is_null() {
                ffi::ghostty_key_event_free(self.event);
            }
            if !self.encoder.is_null() {
                ffi::ghostty_key_encoder_free(self.encoder);
            }
        }
    }
}

/// Encode `text` for pasting into a terminal (honoring bracketed paste mode). Outside
/// the program's marks each line is a Return, one where it ended "\r\n" too (text copied
/// from a Windows file or a web form): libghostty makes each of the two a Return, and a
/// blank line runs what came before it in a REPL, or a shell's empty command.
pub fn encode_paste(text: &str, bracketed: bool) -> Result<Vec<u8>, VtError> {
    crate::sys::init()?;
    if text.len() > crate::limits::IMAGE_BYTES {
        return Err(VtError::LimitExceeded);
    }
    let mut input = match bracketed {
        false => text.replace("\r\n", "\n").into_bytes(),
        true => text.as_bytes().to_vec(),
    };
    let mut needed = 0usize;
    // SAFETY: The encoder may sanitize the mutable copy; NULL with zero capacity asks for its output size.
    let res = unsafe { ffi::ghostty_paste_encode(input.as_mut_ptr().cast(), input.len(), bracketed, ptr::null_mut(), 0, &mut needed) };
    if res == ffi::GHOSTTY_SUCCESS && needed == 0 {
        return Ok(Vec::new());
    }
    if res != ffi::GHOSTTY_OUT_OF_SPACE && res != ffi::GHOSTTY_SUCCESS {
        return Err(VtError::from_ffi(res));
    }
    if needed > input.len() + 12 {
        return Err(VtError::InvalidValue);
    }
    let mut out = vec![0u8; needed];
    let mut written = 0usize;
    // SAFETY: Input and output are distinct owned buffers with the advertised lengths.
    check(unsafe { ffi::ghostty_paste_encode(input.as_mut_ptr().cast(), input.len(), bracketed, out.as_mut_ptr(), out.len(), &mut written) })?;
    if written > out.len() {
        return Err(VtError::InvalidValue);
    }
    out.truncate(written);
    Ok(out)
}

/// Encode a focus-in (`CSI I`) or focus-out (`CSI O`) report.
pub fn encode_focus(focused: bool) -> Vec<u8> {
    let _ = crate::sys::init();
    let ev = if focused { ffi::GHOSTTY_FOCUS_GAINED } else { ffi::GHOSTTY_FOCUS_LOST };
    let mut buf = [0u8; 16];
    let mut written = 0usize;
    // SAFETY: The focus tag is known and Ghostty receives the full writable buffer and a size_t output.
    let res = unsafe { ffi::ghostty_focus_encode(ev, buf.as_mut_ptr().cast(), buf.len(), &mut written) };
    if res == ffi::GHOSTTY_SUCCESS && written <= buf.len() { buf[..written].to_vec() } else { Vec::new() }
}
