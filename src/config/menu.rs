//! Settings overlay (Ctrl+Shift+P): pure model, rendered by the engine and driven by app.rs.
use super::keys;
use super::theme::{ColorConfig, Style, BLOCK_ANIMS, BLOCK_STYLES, PANEL_SIDES, PANEL_STYLES, STYLES};
use super::KtermConfig;
use crate::panel::FIELDS;

pub const ITEMS: usize = 16;
pub const THEME_ITEM: usize = 3;
/// Menu rows that open a sub-page instead of cycling a value.
pub const COLORS_ITEM: usize = 4;
pub const KEYS_ITEM: usize = 14;
pub const PANEL_ITEM: usize = 15;

/// Colors page rows; the engine paints each row's swatch at `SWATCH_COL`.
pub const COLOR_NAMES: [&str; 7] = ["Fondo", "Texto", "Cabecera", "Bloque", "Acento", "Error", "Cursor"];
/// Colors page row past the colors that saves them as a named theme.
pub const SAVE_ROW: usize = COLOR_NAMES.len();
pub const NAME_MAX: usize = 24;
pub const SWATCH_COL: usize = 11;

fn label<T: PartialEq>(list: &[(T, &'static str)], v: T) -> &'static str {
    list.iter().find(|e| e.0 == v).map_or("", |e| e.1)
}

/// The value `dir` places away from `v`, wrapping around.
fn cycle<T: PartialEq + Copy>(list: &[(T, &str)], v: T, dir: i32) -> T {
    let i = list.iter().position(|e| e.0 == v).unwrap_or(0) as i32;
    list[(i + dir).rem_euclid(list.len() as i32) as usize].0
}

fn style(cfg: &KtermConfig) -> &'static Style {
    STYLES.iter().find(|s| s.id == cfg.ui.style).unwrap_or(&STYLES[0])
}

/// Leaves alone what isn't looks: font, opacity, panel side and contents, drop-down mode.
fn apply_style(cfg: &mut KtermConfig, s: &Style) {
    // The style brings its own colors: hand-made ones never saved as a theme would be lost.
    if !all_themes(cfg).iter().any(|(_, c)| **c == cfg.colors) {
        cfg.themes.insert("Respaldo".into(), cfg.colors.clone());
    }
    cfg.ui.style = s.id.into();
    cfg.ui.block_style = s.block;
    cfg.ui.block_anim = s.anim;
    cfg.ui.crt = s.crt;
    cfg.ui.cursor_trail = s.trail;
    cfg.panel.style = s.gauge;
    cfg.colors = s.themes[0].1.clone();
}

/// Every style's themes followed by the user's.
fn all_themes(cfg: &KtermConfig) -> Vec<(&str, &ColorConfig)> {
    STYLES.iter().flat_map(|s| s.themes).map(|(n, c)| (*n, c)).chain(cfg.themes.iter().map(|(n, c)| (n.as_str(), c))).collect()
}

fn theme_name(cfg: &KtermConfig) -> &str {
    all_themes(cfg).into_iter().find(|(_, c)| **c == cfg.colors).map_or("sin guardar", |(n, _)| n)
}

/// Removes the user theme currently applied; built-in ones stay. Returns whether one went.
pub fn delete_theme(cfg: &mut KtermConfig) -> bool {
    let name = cfg.themes.iter().find(|(_, c)| **c == cfg.colors).map(|(n, _)| n.clone());
    name.is_some_and(|n| cfg.themes.remove(&n).is_some())
}

/// Saves the current colors as `name`, replacing a user theme of that name. Built-in names and
/// blank names are refused, since they couldn't be told apart in the Tema row.
pub fn save_theme(cfg: &mut KtermConfig, name: &str) -> bool {
    let name = name.trim();
    if name.is_empty() || STYLES.iter().flat_map(|s| s.themes).any(|(n, _)| n.to_lowercase() == name.to_lowercase()) {
        return false;
    }
    cfg.themes.insert(name.to_string(), cfg.colors.clone());
    true
}

pub fn lines(cfg: &KtermConfig) -> Vec<String> {
    let theme = theme_name(cfg);
    vec![
        format!("Estilo    ‹ {} ›", style(cfg).label),
        format!("Fuente    ‹ {} ›", cfg.font.family),
        format!("Tamaño    ‹ {:.0} ›", cfg.font.size),
        format!("Tema      ‹ {theme} ›"),
        "Colores ›".to_string(),
        format!("Opacidad  ‹ {:.0}% ›", cfg.ui.opacity * 100.0),
        format!("CRT       ‹ {:.0}% ›", cfg.ui.crt * 100.0),
        format!("Barrido CRT ‹ {} ›", yes(cfg.ui.crt_roll)),
        format!("Rastro cursor ‹ {} ›", yes(cfg.ui.cursor_trail)),
        format!("Bloques   ‹ {} ›", yes(cfg.ui.blocks)),
        format!("Forma bloque ‹ {} ›", label(&BLOCK_STYLES, cfg.ui.block_style)),
        format!("Animación ‹ {} ›", label(&BLOCK_ANIMS, cfg.ui.block_anim)),
        format!("Desplegable ‹ {} ›", yes(cfg.ui.quake)),
        match cfg.ui.min_contrast {
            c if c <= 1.0 => "Contraste ‹ libre ›".to_string(),
            c => format!("Contraste ‹ {c:.1}:1 ›"),
        },
        "Controles ›".to_string(),
        "Panel ›".to_string(),
    ]
}

fn yes(on: bool) -> &'static str {
    if on { "sí" } else { "no" }
}

fn color_mut(c: &mut ColorConfig, i: usize) -> &mut [u8; 3] {
    match i {
        0 => &mut c.background,
        1 => &mut c.foreground,
        2 => &mut c.semantic_prompt,
        3 => &mut c.semantic_output,
        4 => &mut c.accent,
        5 => &mut c.error,
        // Editing the cursor pins it; until then it follows the accent.
        _ => c.cursor.get_or_insert(c.accent),
    }
}

/// Colors page: rows with their swatch color; `ch` is the R/G/B channel being edited on `sel`.
pub fn color_lines(cfg: &KtermConfig, sel: usize, ch: usize) -> (Vec<String>, Vec<[u8; 3]>) {
    let mut colors = cfg.colors.clone();
    let (mut lines, swatches): (Vec<_>, Vec<_>) = COLOR_NAMES.iter().enumerate().map(|(i, name)| {
        let c = *color_mut(&mut colors, i);
        let chans = ["R", "G", "B"].iter().zip(c).enumerate().map(|(j, (n, v))| {
            if i == sel && j == ch { format!("‹{n} {v:>3}›") } else { format!(" {n} {v:>3} ") }
        }).collect::<String>();
        (format!("{name:<w$}#{:02X}{:02X}{:02X}  {chans}", c[0], c[1], c[2], w = SWATCH_COL + 5), c)
    }).unzip();
    lines.push(format!("Guardar como tema ›  (actual: {})", theme_name(cfg)));
    (lines, swatches)
}

/// Steps channel `ch` of color row `sel`; `big` jumps 16 so a full sweep is quick.
pub fn nudge(cfg: &mut KtermConfig, sel: usize, ch: usize, dir: i32, big: bool) {
    let v = &mut color_mut(&mut cfg.colors, sel)[ch.min(2)];
    *v = (*v as i32 + dir * if big { 16 } else { 1 }).clamp(0, 255) as u8;
}

/// Shortcuts page: one row per action; `capture` is the row waiting for a new chord.
pub fn key_lines(cfg: &KtermConfig, capture: Option<usize>) -> Vec<String> {
    keys::ACTIONS.iter().enumerate().map(|(i, (id, label, _))| {
        let chords = match keys::binding(&cfg.keys, id) {
            _ if capture == Some(i) => "[ pulsa la combinación ]".to_string(),
            "" => "(sin asignar)".to_string(),
            b => b.replace(' ', "  o  "),
        };
        format!("{label:<18} {chords}")
    }).collect()
}

/// Panel page rows before the info fields: visibility, side and style.
const PANEL_HEAD: usize = 3;

/// Panel page: the head rows, one checkbox per info field, the media files and a row to add one.
pub fn panel_lines(cfg: &KtermConfig) -> Vec<String> {
    let p = &cfg.panel;
    let (side, style) = (label(&PANEL_SIDES, p.side), label(&PANEL_STYLES, p.style));
    [format!("Mostrar  ‹ {} ›", yes(p.show)), format!("Posición ‹ {side} ›"), format!("Vista    ‹ {style} ›")].into_iter()
        .chain(FIELDS.iter().map(|(id, label)| format!("[{}] {label}", if p.fields.iter().any(|f| f == id) { 'x' } else { ' ' })))
        .chain(p.media.iter().map(|m| format!("▶ {}", m.rsplit('/').next().unwrap_or(m).chars().take(40).collect::<String>())))
        .chain(std::iter::once("Añadir gif o video ›".to_string()))
        .collect()
}

/// Index into `panel.media` of a panel page row.
pub fn panel_media(cfg: &KtermConfig, sel: usize) -> Option<usize> {
    sel.checked_sub(PANEL_HEAD + FIELDS.len()).filter(|&i| i < cfg.panel.media.len())
}

/// Changes row `sel` (`dir` steps the lists); a field turned on goes last.
pub fn panel_adjust(cfg: &mut KtermConfig, sel: usize, dir: i32) {
    let p = &mut cfg.panel;
    if sel == 0 {
        p.show = !p.show;
    } else if sel == 1 {
        p.side = cycle(&PANEL_SIDES, p.side, dir);
    } else if sel == 2 {
        p.style = cycle(&PANEL_STYLES, p.style, dir);
    } else if let Some((id, _)) = FIELDS.get(sel - PANEL_HEAD) {
        let before = p.fields.len();
        p.fields.retain(|f| f != id);
        if p.fields.len() == before {
            p.fields.push(id.to_string());
        }
    }
}

/// Steps setting `item` by `dir` (-1/+1), wrapping list values and clamping numeric ones.
pub fn adjust(cfg: &mut KtermConfig, item: usize, dir: i32, fonts: &[String]) {
    let wrap = |i: usize, n: usize| (i as i32 + dir).rem_euclid(n as i32) as usize;
    match item {
        0 => {
            let i = STYLES.iter().position(|s| s.id == cfg.ui.style).map_or(0, |i| wrap(i, STYLES.len()));
            apply_style(cfg, &STYLES[i]);
        }
        1 if !fonts.is_empty() => {
            let i = fonts.iter().position(|f| *f == cfg.font.family).map_or(0, |i| wrap(i, fonts.len()));
            cfg.font.family = fonts[i].clone();
        }
        2 => cfg.font.size = (cfg.font.size + dir as f32).clamp(8.0, 40.0),
        THEME_ITEM => {
            let all: Vec<_> = style(cfg).themes.iter().map(|(_, c)| c).chain(cfg.themes.values()).collect();
            let i = all.iter().position(|c| **c == cfg.colors).map_or(0, |i| wrap(i, all.len()));
            cfg.colors = all[i].clone();
        }
        // Integer steps avoid float drift (0.85 + 0.05 != 0.9).
        5 => cfg.ui.opacity = ((cfg.ui.opacity * 20.0).round() + dir as f32).clamp(6.0, 20.0) / 20.0,
        6 => cfg.ui.crt = ((cfg.ui.crt * 10.0).round() + dir as f32).clamp(0.0, 10.0) / 10.0,
        7 => cfg.ui.crt_roll = !cfg.ui.crt_roll,
        8 => cfg.ui.cursor_trail = !cfg.ui.cursor_trail,
        9 => cfg.ui.blocks = !cfg.ui.blocks,
        10 => cfg.ui.block_style = cycle(&BLOCK_STYLES, cfg.ui.block_style, dir),
        11 => cfg.ui.block_anim = cycle(&BLOCK_ANIMS, cfg.ui.block_anim, dir),
        12 => cfg.ui.quake = !cfg.ui.quake,
        13 => cfg.ui.min_contrast = ((cfg.ui.min_contrast * 2.0).round() + dir as f32).clamp(2.0, 14.0) / 2.0,
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adjust_wraps_and_clamps() {
        let mut cfg = KtermConfig::default();
        adjust(&mut cfg, THEME_ITEM, -1, &[]);
        assert_eq!(cfg.colors, STYLES[0].themes.last().unwrap().1);
        cfg.ui.opacity = 1.0;
        adjust(&mut cfg, 5, 1, &[]);
        assert_eq!(cfg.ui.opacity, 1.0);
        adjust(&mut cfg, 5, -1, &[]);
        assert_eq!(cfg.ui.opacity, 0.95);
        let fonts = ["A".to_string(), "B".to_string()];
        cfg.font.family = "B".into();
        adjust(&mut cfg, 1, 1, &fonts);
        assert_eq!(cfg.font.family, "A");
        assert_eq!(lines(&cfg).len(), ITEMS);
    }

    #[test]
    fn styles_apply_whole_bundle_and_back_up_colors() {
        let mut cfg = KtermConfig::default();
        nudge(&mut cfg, 0, 0, 1, false);
        let mine = cfg.colors.clone();
        for s in STYLES.iter().skip(1).chain(&STYLES[..1]) {
            adjust(&mut cfg, 0, 1, &[]);
            assert_eq!((cfg.ui.style.as_str(), cfg.ui.block_style, cfg.ui.block_anim, cfg.panel.style), (s.id, s.block, s.anim, s.gauge));
            assert_eq!(cfg.colors, s.themes[0].1);
            let saved: KtermConfig = toml::from_str(&toml::to_string(&cfg).unwrap()).unwrap();
            assert_eq!((saved.ui.style, saved.ui.block_style, saved.ui.block_anim), (cfg.ui.style.clone(), s.block, s.anim));
        }
        assert_eq!((cfg.themes.len(), &cfg.themes["Respaldo"]), (1, &mine));
        // Two built-ins with equal names or colors couldn't be told apart in the Tema row.
        let all: Vec<_> = STYLES.iter().flat_map(|s| s.themes).collect();
        assert!(all.iter().enumerate().all(|(i, a)| all[i + 1..].iter().all(|b| a.0 != b.0 && a.1 != b.1)));
    }

    #[test]
    fn panel_page_rows() {
        let mut cfg = KtermConfig::default();
        panel_adjust(&mut cfg, PANEL_HEAD, 1);
        assert!(!cfg.panel.fields.contains(&FIELDS[0].0.to_string()) && panel_lines(&cfg)[PANEL_HEAD].starts_with("[ ]"));
        panel_adjust(&mut cfg, PANEL_HEAD, 1);
        assert_eq!(cfg.panel.fields.last().unwrap(), FIELDS[0].0);
        cfg.panel.media.push("/a/b.gif".into());
        let rows = panel_lines(&cfg);
        let first = PANEL_HEAD + FIELDS.len();
        assert_eq!(rows[first], "▶ b.gif");
        panel_adjust(&mut cfg, 1, -1);
        panel_adjust(&mut cfg, 2, 1);
        assert_eq!((cfg.panel.side, cfg.panel.style), (PANEL_SIDES[3].0, PANEL_STYLES[1].0));
        // Both survive the round trip through kterm.toml.
        let saved: KtermConfig = toml::from_str(&toml::to_string(&cfg).unwrap()).unwrap();
        assert_eq!((saved.panel.side, saved.panel.style), (cfg.panel.side, cfg.panel.style));
        assert_eq!((panel_media(&cfg, first - 1), panel_media(&cfg, first), panel_media(&cfg, rows.len() - 1)), (None, Some(0), None));
    }

    #[test]
    fn color_editing_clamps_and_pins_cursor() {
        let mut cfg = KtermConfig::default();
        nudge(&mut cfg, 0, 0, -1, true);
        assert_eq!(cfg.colors.background[0], 0);
        nudge(&mut cfg, 4, 2, 1, true);
        assert_eq!(cfg.colors.accent[2], 16);
        assert_eq!(cfg.colors.cursor, None);
        nudge(&mut cfg, 6, 1, 1, false);
        assert_eq!(cfg.colors.cursor, Some([255, 177, 16]));
        let (rows, swatches) = color_lines(&cfg, 6, 1);
        assert_eq!((rows.len(), swatches.len(), swatches[6]), (SAVE_ROW + 1, COLOR_NAMES.len(), [255, 177, 16]));
        assert!(rows[6].contains("‹G 177›") && rows[0].starts_with("Fondo"));
    }

    #[test]
    fn named_themes_save_cycle_and_delete() {
        let mut cfg = KtermConfig::default();
        assert!(!save_theme(&mut cfg, "  ") && !save_theme(&mut cfg, "ámbar") && !save_theme(&mut cfg, "Fósforo"));
        nudge(&mut cfg, 0, 0, 1, false);
        assert!(save_theme(&mut cfg, " Noche "));
        assert_eq!(theme_name(&cfg), "Noche");
        let mine = cfg.colors.clone();
        // Cycling wraps from the last built-in into the user themes and back.
        adjust(&mut cfg, THEME_ITEM, 1, &[]);
        assert_eq!(cfg.colors, STYLES[0].themes[0].1);
        adjust(&mut cfg, THEME_ITEM, -1, &[]);
        assert_eq!(cfg.colors, mine);
        assert!(delete_theme(&mut cfg) && cfg.themes.is_empty());
        cfg.colors = STYLES[0].themes[1].1.clone();
        assert!(!delete_theme(&mut cfg));
    }
}
