use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(default)]
pub struct FontConfig {
    pub family: String,
    pub size: f32,
}

impl Default for FontConfig {
    fn default() -> Self {
        Self {
            family: String::from("FiraCode Nerd Font"),
            size: 16.0,
        }
    }
}

// `serde(default)` so configs written by older versions still load and just pick up new keys.
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
#[serde(default)]
pub struct ColorConfig {
    pub background: [u8; 3],
    pub foreground: [u8; 3],
    pub semantic_prompt: [u8; 3],
    pub semantic_output: [u8; 3],
    pub accent: [u8; 3],
    pub error: [u8; 3],
    /// Fixed cursor color, so it doesn't take the color of whatever it sits on (autosuggestions).
    /// None follows the accent; optional so older config files keep matching their preset.
    pub cursor: Option<[u8; 3]>,
}

const RETRO_THEMES: &[(&str, ColorConfig)] = &[
    ("Ámbar", ColorConfig {
        background: [14, 12, 10],
        foreground: [232, 220, 196],
        semantic_prompt: [46, 36, 22],
        semantic_output: [22, 19, 16],
        accent: [255, 176, 0],
        error: [255, 85, 85],
        cursor: None,
    }),
    ("Fósforo", ColorConfig {
        background: [6, 12, 8],
        foreground: [150, 255, 170],
        semantic_prompt: [16, 42, 22],
        semantic_output: [10, 20, 13],
        accent: [80, 255, 120],
        error: [255, 90, 90],
        cursor: None,
    }),
    ("Terminal azul", ColorConfig {
        background: [4, 8, 28],
        foreground: [200, 214, 255],
        semantic_prompt: [16, 28, 78],
        semantic_output: [8, 14, 44],
        accent: [120, 170, 255],
        error: [255, 110, 110],
        cursor: None,
    }),
];

const MODERN_THEMES: &[(&str, ColorConfig)] = &[
    ("Catppuccin", ColorConfig {
        background: [14, 14, 18],
        foreground: [205, 214, 244],
        semantic_prompt: [30, 30, 46],
        semantic_output: [17, 17, 27],
        accent: [203, 166, 247],
        error: [243, 139, 168],
        cursor: None,
    }),
    ("Nord", ColorConfig {
        background: [36, 41, 51],
        foreground: [216, 222, 233],
        semantic_prompt: [59, 66, 82],
        semantic_output: [46, 52, 64],
        accent: [136, 192, 208],
        error: [219, 120, 130],
        cursor: None,
    }),
    ("Tokyo Night", ColorConfig {
        background: [20, 21, 31],
        foreground: [192, 202, 245],
        semantic_prompt: [41, 46, 66],
        semantic_output: [26, 27, 38],
        accent: [122, 162, 247],
        error: [247, 118, 142],
        cursor: None,
    }),
];

const CYBER_THEMES: &[(&str, ColorConfig)] = &[
    ("Neón rojo", ColorConfig {
        background: [8, 5, 8],
        foreground: [240, 225, 228],
        semantic_prompt: [40, 10, 20],
        semantic_output: [15, 8, 12],
        accent: [255, 45, 85],
        error: [255, 200, 40],
        cursor: None,
    }),
    ("Synthwave", ColorConfig {
        background: [18, 10, 34],
        foreground: [240, 220, 255],
        semantic_prompt: [52, 24, 84],
        semantic_output: [27, 15, 49],
        accent: [255, 90, 215],
        error: [255, 120, 90],
        cursor: None,
    }),
    ("Ácido", ColorConfig {
        background: [6, 8, 4],
        foreground: [226, 240, 205],
        semantic_prompt: [30, 42, 8],
        semantic_output: [12, 16, 8],
        accent: [190, 255, 30],
        error: [255, 70, 110],
        cursor: None,
    }),
];

const CTOS_THEMES: &[(&str, ColorConfig)] = &[
    ("ctOS", ColorConfig {
        background: [20, 24, 29],
        foreground: [213, 221, 227],
        semantic_prompt: [42, 50, 59],
        semantic_output: [27, 32, 38],
        accent: [111, 214, 227],
        error: [240, 124, 130],
        cursor: None,
    }),
    ("DedSec", ColorConfig {
        background: [10, 10, 12],
        foreground: [225, 228, 230],
        semantic_prompt: [36, 36, 42],
        semantic_output: [18, 18, 22],
        accent: [143, 217, 182],
        error: [240, 124, 130],
        cursor: None,
    }),
];

const MINIMAL_THEMES: &[(&str, ColorConfig)] = &[
    ("Grafito", ColorConfig {
        background: [24, 24, 24],
        foreground: [212, 212, 212],
        semantic_prompt: [38, 38, 38],
        semantic_output: [30, 30, 30],
        accent: [170, 170, 170],
        error: [224, 108, 117],
        cursor: None,
    }),
    ("Papel", ColorConfig {
        background: [240, 236, 226],
        foreground: [52, 48, 44],
        semantic_prompt: [222, 216, 202],
        semantic_output: [232, 227, 215],
        accent: [150, 72, 30],
        error: [180, 30, 40],
        cursor: None,
    }),
    ("Gruvbox", ColorConfig {
        background: [40, 40, 40],
        foreground: [235, 219, 178],
        semantic_prompt: [60, 56, 54],
        semantic_output: [50, 48, 47],
        accent: [250, 189, 47],
        error: [251, 73, 52],
        cursor: None,
    }),
];

/// Shape of the prompt blocks; the panel and the menus are drawn as the same kind of box.
#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum BlockStyle { Retro, Round, Neon, Hud, Line }

/// Played on a block when its command ends (Slide: on the new prompt; Pulse: while it runs).
#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum BlockAnim { None, Scan, Slide, Pulse, Flash }

pub const BLOCK_STYLES: [(BlockStyle, &str); 5] =
    [(BlockStyle::Retro, "retro"), (BlockStyle::Round, "redondeado"), (BlockStyle::Neon, "neón"), (BlockStyle::Hud, "corchetes"), (BlockStyle::Line, "línea")];
pub const BLOCK_ANIMS: [(BlockAnim, &str); 5] =
    [(BlockAnim::None, "ninguna"), (BlockAnim::Scan, "barrido"), (BlockAnim::Slide, "deslizar"), (BlockAnim::Pulse, "pulso"), (BlockAnim::Flash, "destello")];

/// Global look: picking one sets all of this at once; each piece can still be changed after.
pub struct Style {
    /// Stored in kterm.toml as `ui.style`.
    pub id: &'static str,
    pub label: &'static str,
    pub block: BlockStyle,
    pub anim: BlockAnim,
    pub gauge: PanelStyle,
    pub crt: f32,
    pub trail: bool,
    /// The first one is applied with the style; the theme setting cycles the rest.
    pub themes: &'static [(&'static str, ColorConfig)],
}

pub const STYLES: [Style; 5] = [
    Style { id: "retro", label: "terminal vieja", block: BlockStyle::Retro, anim: BlockAnim::Scan, gauge: PanelStyle::Segments, crt: 0.6, trail: true, themes: RETRO_THEMES },
    Style { id: "modern", label: "moderno", block: BlockStyle::Round, anim: BlockAnim::Slide, gauge: PanelStyle::Graph, crt: 0.0, trail: true, themes: MODERN_THEMES },
    Style { id: "cyberpunk", label: "cyberpunk", block: BlockStyle::Neon, anim: BlockAnim::Pulse, gauge: PanelStyle::Graph, crt: 0.3, trail: true, themes: CYBER_THEMES },
    Style { id: "ctos", label: "ctOS", block: BlockStyle::Hud, anim: BlockAnim::Flash, gauge: PanelStyle::Bars, crt: 0.0, trail: true, themes: CTOS_THEMES },
    Style { id: "minimal", label: "minimalista", block: BlockStyle::Line, anim: BlockAnim::None, gauge: PanelStyle::Text, crt: 0.0, trail: false, themes: MINIMAL_THEMES },
];

impl ColorConfig {
    pub fn cursor(&self) -> [u8; 3] {
        self.cursor.unwrap_or(self.accent)
    }
}

impl Default for ColorConfig {
    fn default() -> Self {
        RETRO_THEMES[0].1.clone()
    }
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(default)]
pub struct UiConfig {
    /// Id of the last global style picked (`STYLES`); decides which themes the menu offers.
    pub style: String,
    pub block_style: BlockStyle,
    pub block_anim: BlockAnim,
    pub opacity: f32,
    /// Scanline strength, 0 disables them.
    pub crt: f32,
    /// Bright band rolling down the screen, like an old CRT monitor.
    pub crt_roll: bool,
    /// Smear the cursor toward where it moved from, typing included.
    pub cursor_trail: bool,
    pub blocks: bool,
    /// Drop-down window: borderless, on top, full width at the top of the screen.
    pub quake: bool,
    /// Drop-down height as a fraction of the monitor.
    pub quake_height: f32,
    /// WCAG contrast ratio text is lifted to against what is behind it (1 = off).
    pub min_contrast: f32,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self { style: "retro".into(), block_style: BlockStyle::Retro, block_anim: BlockAnim::Scan, opacity: 0.85, crt: 0.6, crt_roll: false, cursor_trail: true, blocks: true, quake: false, quake_height: 0.45, min_contrast: 3.0 }
    }
}

#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum PanelSide { Right, Left, Top, Bottom }

/// How rows with a live percentage or rate are drawn under their text.
#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum PanelStyle { Graph, Bars, Segments, Text }

/// Menu order and labels.
pub const PANEL_SIDES: [(PanelSide, &str); 4] =
    [(PanelSide::Right, "derecha"), (PanelSide::Left, "izquierda"), (PanelSide::Top, "arriba"), (PanelSide::Bottom, "abajo")];
pub const PANEL_STYLES: [(PanelStyle, &str); 4] =
    [(PanelStyle::Graph, "gráfica"), (PanelStyle::Bars, "barras"), (PanelStyle::Segments, "segmentos"), (PanelStyle::Text, "texto")];

#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(default)]
pub struct PanelConfig {
    pub show: bool,
    pub side: PanelSide,
    pub style: PanelStyle,
    /// Ids from `panel::FIELDS`, in display order.
    pub fields: Vec<String>,
    /// Gifs, videos or pictures, stacked under the info.
    pub media: Vec<String>,
}

impl Default for PanelConfig {
    fn default() -> Self {
        Self { show: true, side: PanelSide::Right, style: PanelStyle::Graph, fields: crate::panel::FIELDS.iter().map(|f| f.0.to_string()).collect(), media: Vec::new() }
    }
}
