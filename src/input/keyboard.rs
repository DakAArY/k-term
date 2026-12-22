use std::io::Write;
use winit::event::KeyEvent;
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;

use crate::terminal::state::Terminal;
use super::AppMode;

pub fn handle_keypress(
    key_event: &KeyEvent,
    modifiers: &ModifiersState,
    terminal: &mut Terminal,
    writer: &mut Box<dyn Write + Send>,
    mode: &AppMode,
) {
    match mode {
        AppMode::Terminal => handle_terminal_mode(key_event, modifiers, writer, terminal),
        AppMode::Navigation => handle_navigation_mode(key_event, terminal),
    }
}

pub fn paste(text: &str, terminal: &mut Terminal, writer: &mut Box<dyn Write + Send>) {
    terminal.snap_to_bottom();
    if terminal.bracketed_paste {
        // Strip the end marker so pasted content can't break out of bracketed mode and run commands.
        let text = text.replace("\x1b[201~", "");
        let _ = writer.write_all(b"\x1b[200~");
        let _ = writer.write_all(text.as_bytes());
        let _ = writer.write_all(b"\x1b[201~");
    } else {
        let _ = writer.write_all(text.as_bytes());
    }
    let _ = writer.flush();
}

fn handle_terminal_mode(
    key_event: &KeyEvent,
    modifiers: &ModifiersState,
    writer: &mut Box<dyn Write + Send>,
    terminal: &mut Terminal,
) {
    let (ctrl, alt, shift) = (modifiers.control_key(), modifiers.alt_key(), modifiers.shift_key());
    // xterm modifier parameter: 1 + shift + 2*alt + 4*ctrl.
    let m = 1 + shift as u8 + 2 * alt as u8 + 4 * ctrl as u8;
    let ss3_or_csi = |c: char, plain: &str| if m > 1 { format!("\x1b[1;{m}{c}") } else { format!("{plain}{c}") };
    let tilde = |n: u8| if m > 1 { format!("\x1b[{n};{m}~") } else { format!("\x1b[{n}~") };
    let cur = if terminal.app_cursor { "\x1bO" } else { "\x1b[" };

    if terminal.kitty_flags() & 1 != 0
        && let Some(seq) = kitty_disambiguate(key_event, m, ctrl || alt)
    {
        send(&seq, terminal, writer);
        return;
    }

    // Sequences that already encode modifiers return early; the rest get an ESC prefix for Alt.
    let seq: String = match &key_event.logical_key {
        Key::Named(named) => {
            let full = match named {
                NamedKey::PageUp if shift => { terminal.scroll(terminal.rows as isize); return; }
                NamedKey::PageDown if shift => { terminal.scroll(-(terminal.rows as isize)); return; }
                NamedKey::ArrowUp => ss3_or_csi('A', cur),
                NamedKey::ArrowDown => ss3_or_csi('B', cur),
                NamedKey::ArrowRight => ss3_or_csi('C', cur),
                NamedKey::ArrowLeft => ss3_or_csi('D', cur),
                NamedKey::Home => ss3_or_csi('H', cur),
                NamedKey::End => ss3_or_csi('F', cur),
                NamedKey::Insert => tilde(2),
                NamedKey::Delete => tilde(3),
                NamedKey::PageUp => tilde(5),
                NamedKey::PageDown => tilde(6),
                NamedKey::F1 => ss3_or_csi('P', "\x1bO"),
                NamedKey::F2 => ss3_or_csi('Q', "\x1bO"),
                NamedKey::F3 => ss3_or_csi('R', "\x1bO"),
                NamedKey::F4 => ss3_or_csi('S', "\x1bO"),
                NamedKey::F5 => tilde(15),
                NamedKey::F6 => tilde(17),
                NamedKey::F7 => tilde(18),
                NamedKey::F8 => tilde(19),
                NamedKey::F9 => tilde(20),
                NamedKey::F10 => tilde(21),
                NamedKey::F11 => tilde(23),
                NamedKey::F12 => tilde(24),
                _ => String::new(),
            };
            if !full.is_empty() {
                send(&full, terminal, writer);
                return;
            }
            match named {
                NamedKey::Enter => "\r".into(),
                NamedKey::Backspace => if ctrl { "\x08" } else { "\x7f" }.into(),
                NamedKey::Tab => if shift { "\x1b[Z" } else { "\t" }.into(),
                NamedKey::Escape => "\x1b".into(),
                NamedKey::Space => if ctrl { "\0" } else { " " }.into(),
                _ => match &key_event.text {
                    Some(t) if !ctrl => t.to_string(),
                    _ => return,
                },
            }
        }
        Key::Character(c) if ctrl => {
            let b = match c.chars().next() {
                Some(ch) if ch.is_ascii_alphabetic() || ('@'..='_').contains(&ch) => ch.to_ascii_uppercase() as u8 & 0x1f,
                Some(' ' | '2') => 0,
                Some('/') => 0x1f,
                Some('?' | '8') => 0x7f,
                _ => return,
            };
            (b as char).to_string()
        }
        // Prefer `text`: it carries dead-key / compose results (á, ñ, ü...) that logical_key doesn't.
        Key::Character(c) => key_event.text.as_deref().unwrap_or(c.as_str()).to_string(),
        _ => match &key_event.text {
            Some(t) if !ctrl => t.to_string(),
            _ => return,
        },
    };

    if alt { send(&format!("\x1b{seq}"), terminal, writer) } else { send(&seq, terminal, writer) }
}

/// Kitty "disambiguate escape codes": keys whose legacy bytes collide (Esc, Ctrl+I vs Tab,
/// Shift+Enter vs Enter, Ctrl/Alt+letter) become `CSI code ; mods u`. Everything else stays legacy.
fn kitty_disambiguate(ev: &KeyEvent, m: u8, ctrl_or_alt: bool) -> Option<String> {
    let code = match &ev.logical_key {
        Key::Named(NamedKey::Escape) => 27,
        Key::Named(NamedKey::Enter) if m > 1 => 13,
        Key::Named(NamedKey::Tab) if m > 1 => 9,
        Key::Named(NamedKey::Backspace) if m > 1 => 127,
        Key::Named(NamedKey::Space) if ctrl_or_alt => 32,
        // The protocol reports the unshifted key; shift travels in the modifier field.
        Key::Character(_) if ctrl_or_alt => match ev.key_without_modifiers() {
            Key::Character(c) => c.chars().next()?.to_lowercase().next()? as u32,
            _ => return None,
        },
        _ => return None,
    };
    Some(if m > 1 { format!("\x1b[{code};{m}u") } else { format!("\x1b[{code}u") })
}

fn send(seq: &str, terminal: &mut Terminal, writer: &mut Box<dyn Write + Send>) {
    terminal.snap_to_bottom();
    terminal.selection = None;
    let _ = writer.write_all(seq.as_bytes());
    let _ = writer.flush();
}

fn handle_navigation_mode(key_event: &KeyEvent, terminal: &mut Terminal) {
    if let Key::Character(c) = &key_event.logical_key {
        match c.as_str() {
            "j" => terminal.scroll(-1),
            "k" => terminal.scroll(1),
            "d" => terminal.scroll(-10),
            "u" => terminal.scroll(10),
            "G" => terminal.snap_to_bottom(),
            _ => {}
        }
    }
}
