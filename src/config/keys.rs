//! Rebindable shortcuts. A chord is written "ctrl+shift+f" (modifiers in ctrl, alt, shift, super
//! order, then the key); one action can hold several chords separated by spaces.
use std::collections::BTreeMap;
use winit::keyboard::{Key, ModifiersState, NamedKey};

/// (id stored in kterm.toml, menu label, default chords).
pub const ACTIONS: &[(&str, &str, &str)] = &[
    ("settings", "Ajustes", "ctrl+shift+p"),
    ("new_tab", "Nueva pestaña", "ctrl+shift+t"),
    ("close_tab", "Cerrar pestaña", "ctrl+shift+w"),
    ("next_tab", "Pestaña siguiente", "ctrl+tab ctrl+pagedown"),
    ("prev_tab", "Pestaña anterior", "ctrl+shift+tab ctrl+pageup"),
    ("copy", "Copiar", "ctrl+shift+c"),
    ("paste", "Pegar", "ctrl+shift+v"),
    ("search", "Buscar", "ctrl+shift+f"),
    ("filter", "Filtrar bloque", "ctrl+shift+g"),
    ("history", "Historial", "ctrl+shift+h"),
    ("hints", "Hints (abrir/copiar)", "ctrl+shift+e"),
    ("fold", "Plegar bloque", "ctrl+shift+z"),
    ("block_prev", "Bloque anterior", "ctrl+shift+arrowup"),
    ("block_next", "Bloque siguiente", "ctrl+shift+arrowdown"),
    ("copy_command", "Copiar comando", "ctrl+shift+x"),
    ("copy_output", "Copiar salida", ""),
    ("rerun", "Repetir comando", "ctrl+shift+r"),
    ("panel", "Panel", "ctrl+shift+i"),
    ("nav_mode", "Modo navegación", "ctrl+shift+space"),
    ("zoom_in", "Zoom +", "ctrl+= ctrl+shift++ ctrl++"),
    ("zoom_out", "Zoom -", "ctrl+-"),
    ("zoom_reset", "Zoom normal", "ctrl+0"),
];

/// Chord for a key press, or None for a bare modifier.
pub fn chord(key: &Key, m: ModifiersState) -> Option<String> {
    let name = match key {
        Key::Named(NamedKey::Shift | NamedKey::Control | NamedKey::Alt | NamedKey::Super) => return None,
        Key::Named(n) => format!("{n:?}").to_lowercase(),
        Key::Character(c) => c.to_lowercase(),
        _ => return None,
    };
    let mods = [(m.control_key(), "ctrl+"), (m.alt_key(), "alt+"), (m.shift_key(), "shift+"), (m.super_key(), "super+")];
    Some(mods.iter().filter(|(on, _)| *on).map(|(_, p)| *p).collect::<String>() + &name)
}

/// Bindings for `id`, falling back to the default when the config doesn't mention it.
pub fn binding<'a>(keys: &'a BTreeMap<String, String>, id: &str) -> &'a str {
    keys.get(id).map(String::as_str).or_else(|| ACTIONS.iter().find(|a| a.0 == id).map(|a| a.2)).unwrap_or("")
}

pub fn action(keys: &BTreeMap<String, String>, chord: &str) -> Option<&'static str> {
    ACTIONS.iter().map(|a| a.0).find(|id| binding(keys, id).split_whitespace().any(|c| c == chord))
}

/// Sets `id` to `chords`, taking them away from any other action so one key never does two things.
pub fn rebind(keys: &mut BTreeMap<String, String>, id: &str, chords: &str) {
    let new: Vec<&str> = chords.split_whitespace().collect();
    for (other, ..) in ACTIONS {
        let kept: Vec<&str> = binding(keys, other).split_whitespace().filter(|c| !new.contains(c)).collect();
        keys.insert(other.to_string(), kept.join(" "));
    }
    keys.insert(id.to_string(), chords.to_string());
}

pub fn fill_defaults(keys: &mut BTreeMap<String, String>) {
    for (id, _, default) in ACTIONS {
        keys.entry(id.to_string()).or_insert_with(|| default.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebind_moves_chord() {
        let mut keys = BTreeMap::new();
        assert_eq!(action(&keys, "ctrl+shift+f"), Some("search"));
        rebind(&mut keys, "history", "ctrl+shift+f");
        assert_eq!(action(&keys, "ctrl+shift+f"), Some("history"));
        assert_eq!(binding(&keys, "search"), "");
        assert_eq!(action(&keys, "ctrl+pagedown"), Some("next_tab"));
        let m = ModifiersState::CONTROL | ModifiersState::SHIFT;
        assert_eq!(chord(&Key::Named(NamedKey::ArrowUp), m).as_deref(), Some("ctrl+shift+arrowup"));
        assert_eq!(chord(&Key::Character("F".into()), m).as_deref(), Some("ctrl+shift+f"));
    }
}
