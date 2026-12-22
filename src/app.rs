use anyhow::Result;
use arboard::{Clipboard, LinuxClipboardKind, SetExtLinux, GetExtLinux};
use portable_pty::{MasterPty, PtySize};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use crate::terminal::graphics::Parser;
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::platform::wayland::{ActiveEventLoopExtWayland, WindowAttributesExtWayland};
use winit::window::{Window, WindowId, WindowLevel};

use crate::config::{keys, menu, theme::BlockAnim, KtermConfig};
use crate::input::{keyboard::{handle_keypress, paste}, AppMode};
use crate::panel;
use crate::pty::shell::spawn_interactive_shell;
use crate::render::engine::{Chrome, MenuView, RenderState};
use crate::terminal::state::{Hint, HintKind, Search, Terminal};

/// Commands at least this long trigger a desktop notification if the user looked away.
const LONG_COMMAND: Duration = Duration::from_secs(10);
/// Longest a synchronized update (?2026) may hold the screen, so a crashed app can't freeze it.
const SYNC_TIMEOUT: Duration = Duration::from_millis(150);
/// History rows shown at once in the overlay.
const HISTORY_ROWS: usize = 15;

/// Home-row first so the most common labels are the easiest to type.
const HINT_KEYS: &[u8] = b"asdfjklghqwertyuiopzxcvbnm";

/// Keyboard hints: on-screen targets, their labels and what has been typed so far.
struct Hints {
    targets: Vec<Hint>,
    labels: Vec<String>,
    typed: String,
}

/// Prefix-free labels: all one letter when they fit, otherwise all two letters.
fn hint_labels(n: usize) -> Vec<String> {
    let k = HINT_KEYS.len();
    let ch = |i: usize| HINT_KEYS[i] as char;
    if n <= k {
        (0..n).map(|i| ch(i).to_string()).collect()
    } else {
        (0..n.min(k * k)).map(|i| format!("{}{}", ch(i / k), ch(i % k))).collect()
    }
}

/// Single-instance control socket used by `k-term --toggle`.
fn socket_path() -> PathBuf {
    match std::env::var("XDG_RUNTIME_DIR") {
        Ok(dir) => PathBuf::from(dir).join("kterm.sock"),
        Err(_) => std::env::temp_dir().join(format!("kterm-{}.sock", std::env::var("USER").unwrap_or_default())),
    }
}

/// Listens for "toggle" from `k-term --toggle`, which the user binds to a key in their WM/DE:
/// winit can't grab a global hotkey itself (and Wayland forbids it).
fn spawn_control_socket(proxy: EventLoopProxy<AppEvent>) {
    let path = socket_path();
    // A live instance already owns it; a stale file left by a crash is replaced.
    if UnixStream::connect(&path).is_ok() {
        return;
    }
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => return eprintln!("kterm: {}: {e}", path.display()),
    };
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    thread::spawn(move || {
        for mut conn in listener.incoming().flatten() {
            let mut buf = [0u8; 16];
            // A client that connects and never writes must not wedge the toggle listener.
            let _ = conn.set_read_timeout(Some(Duration::from_secs(1)));
            let n = conn.read(&mut buf).unwrap_or(0);
            if &buf[..n] == b"toggle" && proxy.send_event(AppEvent::Toggle).is_err() {
                break;
            }
        }
    });
}

/// Polls the config file's mtime so edits apply without a restart.
// shortcut: 1 s polling, no inotify; switch to the notify crate if the delay or wakeups matter.
fn spawn_config_watcher(proxy: EventLoopProxy<AppEvent>) {
    let Some(path) = KtermConfig::path() else { return };
    thread::spawn(move || {
        let mtime = || std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        let mut last = mtime();
        loop {
            thread::sleep(Duration::from_secs(1));
            let now = mtime();
            if now != last {
                last = now;
                if proxy.send_event(AppEvent::ConfigChanged).is_err() {
                    break;
                }
            }
        }
    });
}

/// Modal overlays drawn by the engine's menu pass; each owns the keyboard while open.
enum Overlay {
    Settings(usize),
    /// Theme color editor: row and R/G/B channel; every step repaints the terminal behind it.
    Colors { sel: usize, ch: usize },
    /// Typing the name the current colors are saved under.
    SaveTheme(String),
    Keys { sel: usize, capture: bool },
    Panel(usize),
    /// Typing or pasting the path of a gif/video for the panel.
    AddMedia(String),
    History { query: String, sel: usize },
    /// Right-click popup at a window pixel; `block` is the block under the click.
    Context { block: Option<u32>, sel: usize, pos: (f32, f32) },
}

/// Context menu entries (action ids of `keys::ACTIONS`); block ones only when clicking a block.
const BLOCK_ITEMS: [&str; 7] = ["copy_command", "copy_output", "rerun", "fold", "filter", "block_prev", "block_next"];
const GENERAL_ITEMS: [&str; 8] = ["copy", "paste", "search", "history", "hints", "new_tab", "panel", "settings"];

#[derive(Debug)]
pub enum AppEvent {
    Wakeup(u64),
    ShellExited(u64),
    Toggle,
    ConfigChanged,
    PanelInfo(panel::Update),
    /// (run it belongs to, index in `panel.media`, picture); a stale run's frames are dropped.
    PanelFrame(Weak<()>, usize, Arc<panel::Frame>),
}

/// One tab: a shell, its PTY and the emulator state fed by it.
struct Session {
    id: u64,
    terminal: Terminal,
    master_pty: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    pty_buffer: Arc<Mutex<Vec<u8>>>,
    parser: Parser,
    title: Option<String>,
    /// Exit code of a command that finished while this tab was in the background.
    notify: Option<i32>,
}

impl Session {
    fn spawn(id: u64, cfg: &KtermConfig, size: PtySize, cwd: Option<&str>, proxy: EventLoopProxy<AppEvent>) -> Result<Self> {
        let (cols, rows) = (size.cols as usize, size.rows as usize);
        let pty = spawn_interactive_shell(size, cwd)?;
        let mut reader = pty.master.try_clone_reader()?;
        let pty_buffer = Arc::new(Mutex::new(Vec::with_capacity(64 * 1024)));
        let buf = pty_buffer.clone();

        thread::spawn(move || {
            let mut local_buf = [0u8; 8192];
            loop {
                match reader.read(&mut local_buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut b = buf.lock().unwrap();
                        b.extend_from_slice(&local_buf[..n]);
                        let _ = proxy.send_event(AppEvent::Wakeup(id));

                        // Backpressure: let the UI thread drain before reading more.
                        while b.len() > 1024 * 1024 {
                            drop(b);
                            thread::sleep(Duration::from_millis(5));
                            b = buf.lock().unwrap();
                        }
                    }
                }
            }
            let _ = proxy.send_event(AppEvent::ShellExited(id));
        });

        Ok(Self {
            id,
            terminal: Terminal::new(cols, rows, cfg.colors.foreground, cfg.colors.background),
            master_pty: pty.master,
            writer: pty.writer,
            pty_buffer,
            parser: Parser::default(),
            title: None,
            notify: None,
        })
    }

    fn label(&self, index: usize) -> String {
        let mark = match self.notify {
            Some(0) => "✓ ",
            Some(_) => "✗ ",
            None => "",
        };
        let dir = || self.terminal.cwd.as_deref().map(|p| p.rsplit('/').find(|s| !s.is_empty()).unwrap_or("/").to_string());
        let name = self.title.clone().or_else(dir).unwrap_or_else(|| "shell".into());
        format!("{} {mark}{name}", index + 1)
    }
}

struct KTermApp {
    sessions: Vec<Session>,
    active: usize,
    next_id: u64,
    proxy: EventLoopProxy<AppEvent>,
    app_mode: AppMode,
    modifiers: ModifiersState,
    // Kept alive for the whole session: on X11/Wayland copied text vanishes when the owner drops.
    clipboard: Option<Clipboard>,
    mouse_pos: PhysicalPosition<f64>,
    selecting: bool,
    /// Last left press (time, cell) and its multi-click count: 1 = char, 2 = word, 3 = line.
    last_click: Option<(Instant, (usize, usize))>,
    click_count: u8,
    /// Button held while an app has mouse tracking on (xterm codes 0-2), for drag reports.
    mouse_held: Option<u8>,
    /// Fraction of a line left over from the last scroll event.
    scroll_rest: f64,
    overlay: Option<Overlay>,
    hints: Option<Hints>,
    focused: bool,
    visible: bool,
    /// Drop-down mode currently applied to the window, to only touch it when the setting flips.
    quake_applied: bool,
    config: KtermConfig,
    /// Size from the config file; Ctrl+0 returns here after zooming.
    base_font_size: f32,
    window: Option<Arc<Window>>,
    render_state: Option<RenderState>,
    hover_block: Option<u32>,
    /// Outlives each run, so reopening the panel shows the last values at once.
    panel_info: panel::Info,
    /// Keep-alive of the panel threads and the media list they were started with.
    panel_run: Option<(Arc<()>, Vec<String>)>,
}

impl KTermApp {
    fn tab(&mut self) -> &mut Session {
        &mut self.sessions[self.active]
    }

    fn redraw(&self) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn sync_title(&self) {
        if let (Some(window), Some(s)) = (&self.window, self.sessions.get(self.active)) {
            window.set_title(s.title.as_deref().unwrap_or("k-term"));
        }
    }

    fn sync_grid_size(&mut self) {
        let Some(render_state) = &mut self.render_state else { return };
        render_state.set_tab_bar(self.sessions.len() > 1);
        let (cols, rows) = render_state.grid_size();
        let cell = (render_state.exact_font_width, render_state.exact_font_height);
        let size = render_state.pty_size();
        for s in &mut self.sessions {
            let grid_changed = (cols, rows) != (s.terminal.cols, s.terminal.rows);
            if !grid_changed && cell == s.terminal.cell_px {
                continue;
            }
            s.terminal.cell_px = cell;
            if grid_changed {
                s.terminal.resize(cols, rows);
                // Reflow rebuilds scrollback, so selection coordinates and search row ids are stale.
                s.terminal.selection = None;
                s.terminal.search = None;
            }
            let _ = s.master_pty.resize(size);
        }
    }

    fn new_tab(&mut self) {
        let size = self.render_state.as_ref().map_or(PtySize::default(), |r| r.pty_size());
        let cwd = self.sessions.get(self.active).and_then(|s| s.terminal.cwd.clone());
        match Session::spawn(self.next_id, &self.config, size, cwd.as_deref(), self.proxy.clone()) {
            Ok(s) => {
                self.next_id += 1;
                self.sessions.push(s);
                self.switch_tab(self.sessions.len() - 1);
                self.sync_grid_size();
            }
            Err(e) => eprintln!("kterm: cannot open tab: {e}"),
        }
    }

    fn switch_tab(&mut self, index: usize) {
        if index < self.sessions.len() {
            self.active = index;
            self.tab().notify = None;
            self.sync_title();
            self.redraw();
        }
    }

    /// Drops a tab; its PTY master closes, which hangs up the shell.
    fn remove_tab(&mut self, index: usize, event_loop: &ActiveEventLoop) {
        if index >= self.sessions.len() {
            return;
        }
        self.sessions.remove(index);
        if self.sessions.is_empty() {
            event_loop.exit();
            return;
        }
        if self.active > index || self.active == self.sessions.len() {
            self.active -= 1;
        }
        self.switch_tab(self.active);
        self.sync_grid_size();
    }

    /// Forwards a mouse event to the app when it enabled tracking. Shift bypasses it so local
    /// selection still works inside vim/htop. Returns whether the event was consumed.
    fn report_mouse(&mut self, button: u8, pressed: bool, motion: bool) -> bool {
        let Some((row, col)) = self.mouse_cell() else { return false };
        let (mods, held) = (self.modifiers, self.mouse_held);
        let s = self.tab();
        let t = &s.terminal;
        if t.mouse_mode == 0 || mods.shift_key() {
            return false;
        }
        if motion && !(t.mouse_mode == 1003 || (t.mouse_mode == 1002 && held.is_some())) {
            return true;
        }
        let mods = 8 * mods.alt_key() as u8 + 16 * mods.control_key() as u8;
        let code = button + mods + if motion { 32 } else { 0 };
        let seq = if t.mouse_sgr {
            format!("\x1b[<{code};{};{}{}", col + 1, row + 1, if pressed { 'M' } else { 'm' }).into_bytes()
        } else {
            // Legacy X10 encoding: release is button 3, coordinates capped at 223.
            let code = if pressed || button >= 64 { code } else { 3 + mods };
            let enc = |v: usize| (v + 33).min(255) as u8;
            vec![0x1b, b'[', b'M', 32 + code, enc(col), enc(row)]
        };
        let _ = s.writer.write_all(&seq);
        true
    }

    /// Starts, restarts or stops the panel threads to match the config and window visibility.
    fn sync_panel(&mut self) {
        let want = (self.visible && self.config.panel.show).then(|| self.config.panel.media.clone());
        if want.as_ref() == self.panel_run.as_ref().map(|r| &r.1) {
            return;
        }
        if let Some(rs) = &mut self.render_state {
            rs.clear_panel();
        }
        self.panel_run = want.map(|media| (panel::start(&media, &self.proxy), media));
    }

    fn apply_config(&mut self) {
        let (fg, bg) = (self.config.colors.foreground, self.config.colors.background);
        for s in &mut self.sessions {
            s.terminal.set_default_colors(fg, bg);
        }
        if let Some(rs) = &mut self.render_state {
            rs.set_config(self.config.clone());
        }
        if self.config.ui.quake != self.quake_applied {
            self.apply_window_mode();
        }
        self.sync_grid_size();
        self.sync_panel();
    }

    fn apply_window_mode(&mut self) {
        let Some(w) = &self.window else { return };
        let quake = self.config.ui.quake;
        self.quake_applied = quake;
        w.set_decorations(!quake);
        w.set_window_level(if quake { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal });
        w.set_maximized(!quake);
        // Wayland reports no monitor for a new window; there the compositor's window rules place it.
        if let Some(m) = w.current_monitor().filter(|_| quake) {
            w.set_outer_position(m.position());
            let h = (m.size().height as f32 * self.config.ui.quake_height.clamp(0.1, 1.0)) as u32;
            let _ = w.request_inner_size(PhysicalSize::new(m.size().width, h));
        }
    }

    /// Creates the window and its renderer; false if the compositor refused.
    fn open_window(&mut self, event_loop: &ActiveEventLoop) -> bool {
        let window_attributes = Window::default_attributes()
            .with_title("k-term")
            // app_id on Wayland (WM_CLASS on X11): compositor window rules match on it.
            .with_name("k-term", "k-term")
            .with_maximized(!self.config.ui.quake)
            .with_transparent(true);

        let window = match event_loop.create_window(window_attributes) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                eprintln!("kterm: cannot create window: {e}");
                return false;
            }
        };
        self.window = Some(window.clone());
        if self.config.ui.quake {
            self.apply_window_mode();
        }
        self.render_state = Some(pollster::block_on(RenderState::new(window, self.config.clone())));
        // Not every platform sends an initial Resized, so size the PTY right away.
        self.sync_grid_size();
        self.sync_title();
        true
    }

    fn handle_hint_key(&mut self, key: &Key) {
        let Some(h) = self.hints.as_mut() else { return };
        match key {
            Key::Named(NamedKey::Backspace) => {
                h.typed.pop();
                return;
            }
            Key::Character(c) => h.typed.push_str(&c.to_lowercase()),
            Key::Named(NamedKey::Shift | NamedKey::Control | NamedKey::Alt | NamedKey::Super) => return,
            _ => {
                self.hints = None;
                return;
            }
        }
        let mut hits = h.labels.iter().enumerate().filter(|(_, l)| l.starts_with(&h.typed));
        let (first, more) = (hits.next(), hits.next().is_some());
        let target = match first {
            Some((i, label)) if !more && *label == h.typed => h.targets[i].clone(),
            Some(_) => return,
            None => {
                self.hints = None;
                return;
            }
        };
        self.hints = None;
        // Shift on the last letter copies; hashes have nothing to open, so they always copy.
        if self.modifiers.shift_key() || target.4 == HintKind::Hash {
            self.set_clipboard(target.3);
        } else {
            Self::spawn_detached("xdg-open", &[&target.3]);
        }
    }

    /// Finished commands from every tab, newest first, one entry per distinct command line.
    fn history(&self, query: &str) -> Vec<(&str, i32, Duration)> {
        let q = query.to_lowercase();
        let mut all: Vec<_> = self.sessions.iter().flat_map(|s| s.terminal.commands.values())
            .filter_map(|m| Some((m.started?, m.exit?, m.duration.unwrap_or_default(), m.command.as_str())))
            .filter(|e| !e.3.is_empty() && e.3.to_lowercase().contains(&q))
            .collect();
        all.sort_by_key(|e| std::cmp::Reverse(e.0));
        let mut seen = HashSet::new();
        all.retain(|e| seen.insert(e.3));
        all.into_iter().map(|e| (e.3, e.1, e.2)).collect()
    }

    fn menu_view(&self) -> Option<MenuView> {
        Some(match self.overlay.as_ref()? {
            Overlay::Settings(sel) => MenuView {
                title: "░▒▓ AJUSTES ▓▒░".into(),
                hint: if *sel == menu::THEME_ITEM { "←→ cambiar tema  Supr borrar el tuyo  Esc cerrar" } else { "↑↓ elegir  ←→ cambiar  Esc cerrar" },
                lines: menu::lines(&self.config),
                selected: *sel,
                swatches: Vec::new(),
                anchor: None,
            },
            Overlay::Colors { sel, ch } => {
                let (lines, swatches) = menu::color_lines(&self.config, *sel, *ch);
                MenuView {
                    title: "░▒▓ COLORES ▓▒░".into(),
                    hint: if *sel == menu::SAVE_ROW { "Enter poner nombre y guardar  Esc volver" } else { "↑↓ color  Tab canal  ←→ ajustar (Shift ×16)  Esc volver" },
                    lines,
                    selected: *sel,
                    swatches,
                    anchor: None,
                }
            }
            Overlay::SaveTheme(name) => MenuView {
                title: "░▒▓ GUARDAR TEMA ▓▒░".into(),
                hint: "Enter guardar (mismo nombre reemplaza)  Esc volver",
                lines: std::iter::once(format!("Nombre: {name}_"))
                    .chain(self.config.themes.keys().map(|n| format!("  · {n}")))
                    .collect(),
                selected: 0,
                swatches: Vec::new(),
                anchor: None,
            },
            Overlay::Keys { sel, capture } => MenuView {
                title: "░▒▓ CONTROLES ▓▒░".into(),
                hint: if *capture { "pulsa la nueva combinación  Esc cancelar" } else { "Enter cambiar  Supr restablecer  Esc volver" },
                lines: menu::key_lines(&self.config, capture.then_some(*sel)),
                selected: *sel,
                swatches: Vec::new(),
                anchor: None,
            },
            Overlay::Panel(sel) => MenuView {
                title: "░▒▓ PANEL ▓▒░".into(),
                hint: if menu::panel_media(&self.config, *sel).is_some() { "Supr quitar  Esc volver" } else { "↑↓ elegir  ←→ cambiar  Esc volver" },
                lines: menu::panel_lines(&self.config),
                selected: *sel,
                swatches: Vec::new(),
                anchor: None,
            },
            Overlay::AddMedia(path) => MenuView {
                title: "░▒▓ AÑADIR GIF O VIDEO ▓▒░".into(),
                hint: if path.is_empty() || panel::media_path(path).is_file() { "escribe o pega la ruta  Enter añadir  Esc volver" } else { "ese archivo no existe  Esc volver" },
                // The tail is the part being typed, so that is what a long path keeps visible.
                lines: vec![format!("Ruta: {}_", path.chars().skip(path.chars().count().saturating_sub(60)).collect::<String>())],
                selected: 0,
                swatches: Vec::new(),
                anchor: None,
            },
            Overlay::History { query, sel } => {
                let entries = self.history(query);
                let start = sel.saturating_sub(HISTORY_ROWS - 1);
                let mut lines: Vec<String> = entries.iter().skip(start).take(HISTORY_ROWS).map(|(cmd, code, d)| {
                    let mark = if *code == 0 { "✓".to_string() } else { format!("✗ {code}") };
                    format!("{mark:<5} {:>7.1}s  {}", d.as_secs_f32(), cmd.chars().take(70).collect::<String>())
                }).collect();
                if lines.is_empty() {
                    lines.push("(sin resultados)".into());
                }
                MenuView {
                    title: format!("HISTORIAL  {query}_"),
                    hint: "escribe para filtrar  Enter ejecutar  Tab insertar  Esc cerrar",
                    lines,
                    selected: sel - start,
                    swatches: Vec::new(),
                    anchor: None,
                }
            }
            Overlay::Context { block, sel, pos } => {
                let t = &self.sessions[self.active].terminal;
                let title = block.and_then(|id| t.commands.get(&id)).map(|m| m.command.as_str()).filter(|c| !c.is_empty());
                MenuView {
                    title: title.map_or("░▒▓ MENÚ ▓▒░".into(), |c| format!("▸ {}", c.chars().take(40).collect::<String>())),
                    hint: "Enter elegir  Esc cerrar",
                    lines: self.context_items(*block).iter().map(|&id| {
                        let label = match id {
                            "fold" if block.is_some_and(|b| t.folded.contains(&b)) => "Desplegar bloque",
                            _ => keys::ACTIONS.iter().find(|a| a.0 == id).map_or(id, |a| a.1),
                        };
                        let chord = keys::binding(&self.config.keys, id).split_whitespace().next().unwrap_or("");
                        format!("{label:<20} {chord}")
                    }).collect(),
                    selected: *sel,
                    swatches: Vec::new(),
                    anchor: Some(*pos),
                }
            }
        })
    }

    fn context_items(&self, block: Option<u32>) -> Vec<&'static str> {
        let t = &self.sessions[self.active].terminal;
        let done = block.and_then(|id| t.commands.get(&id)).is_some_and(|m| m.exit.is_some());
        let block_items = BLOCK_ITEMS.iter().filter(|_| block.is_some()).filter(|&&a| done || a != "rerun");
        // Plain copy only means something with a text selection; the block items cover the rest.
        block_items.chain(GENERAL_ITEMS.iter().filter(|&&a| a != "copy" || t.selection.is_some())).copied().collect()
    }

    /// Runs `action` on `block` (header button or context menu); "menu" opens the popup at the mouse.
    fn run_on_block(&mut self, block: Option<u32>, action: &str, event_loop: &ActiveEventLoop) {
        if block.is_some() {
            self.tab().terminal.selected_block = block;
        }
        if action == "menu" {
            self.overlay = Some(Overlay::Context { block, sel: 0, pos: (self.mouse_pos.x as f32, self.mouse_pos.y as f32) });
        } else {
            self.run_action(action, event_loop);
        }
        self.redraw();
    }

    /// Keys while an overlay is open; returns the overlay to keep showing (None closes it).
    fn handle_overlay_key(&mut self, overlay: Overlay, key: &Key, chord: Option<String>, action: Option<&str>) -> Option<Overlay> {
        let named = match key {
            Key::Named(n) => Some(*n),
            _ => None,
        };
        let capturing = matches!(overlay, Overlay::Keys { capture: true, .. });
        match (&overlay, action) {
            (Overlay::Settings(_), Some("settings")) | (Overlay::History { .. }, Some("history")) if !capturing => return None,
            (_, Some("settings")) if !capturing => return Some(Overlay::Settings(0)),
            (_, Some("history")) if !capturing => return Some(Overlay::History { query: String::new(), sel: 0 }),
            _ => {}
        }
        match overlay {
            Overlay::Settings(sel) => match named {
                Some(NamedKey::ArrowUp) => Some(Overlay::Settings((sel + menu::ITEMS - 1) % menu::ITEMS)),
                Some(NamedKey::ArrowDown) => Some(Overlay::Settings((sel + 1) % menu::ITEMS)),
                Some(NamedKey::Enter | NamedKey::Space | NamedKey::ArrowRight) if sel == menu::KEYS_ITEM => Some(Overlay::Keys { sel: 0, capture: false }),
                Some(NamedKey::Enter | NamedKey::Space | NamedKey::ArrowRight) if sel == menu::COLORS_ITEM => Some(Overlay::Colors { sel: 0, ch: 0 }),
                Some(NamedKey::Enter | NamedKey::Space | NamedKey::ArrowRight) if sel == menu::PANEL_ITEM => Some(Overlay::Panel(0)),
                Some(dir @ (NamedKey::ArrowLeft | NamedKey::ArrowRight | NamedKey::Enter | NamedKey::Space)) => {
                    let step = if dir == NamedKey::ArrowLeft { -1 } else { 1 };
                    let fonts = self.render_state.as_ref().map(|r| r.fonts.clone()).unwrap_or_default();
                    menu::adjust(&mut self.config, sel, step, &fonts);
                    self.base_font_size = self.config.font.size;
                    self.config.save();
                    self.apply_config();
                    Some(Overlay::Settings(sel))
                }
                Some(NamedKey::Delete) if sel == menu::THEME_ITEM => {
                    if menu::delete_theme(&mut self.config) {
                        self.config.save();
                    }
                    Some(Overlay::Settings(sel))
                }
                Some(NamedKey::Escape) => None,
                _ => Some(Overlay::Settings(sel)),
            },
            Overlay::Colors { sel, ch } => {
                let n = menu::SAVE_ROW + 1;
                match named {
                    Some(NamedKey::Enter | NamedKey::ArrowRight) if sel == menu::SAVE_ROW => Some(Overlay::SaveTheme(String::new())),
                    Some(NamedKey::ArrowLeft) if sel == menu::SAVE_ROW => Some(Overlay::Colors { sel, ch }),
                    Some(NamedKey::ArrowUp) => Some(Overlay::Colors { sel: (sel + n - 1) % n, ch }),
                    Some(NamedKey::ArrowDown) => Some(Overlay::Colors { sel: (sel + 1) % n, ch }),
                    Some(NamedKey::Tab) => Some(Overlay::Colors { sel, ch: (ch + if self.modifiers.shift_key() { 2 } else { 1 }) % 3 }),
                    Some(dir @ (NamedKey::ArrowLeft | NamedKey::ArrowRight)) => {
                        menu::nudge(&mut self.config, sel, ch, if dir == NamedKey::ArrowLeft { -1 } else { 1 }, self.modifiers.shift_key());
                        self.config.save();
                        self.apply_config();
                        Some(Overlay::Colors { sel, ch })
                    }
                    Some(NamedKey::Escape) => Some(Overlay::Settings(menu::COLORS_ITEM)),
                    _ => Some(Overlay::Colors { sel, ch }),
                }
            }
            Overlay::SaveTheme(mut name) => {
                match key {
                    Key::Named(NamedKey::Escape) => return Some(Overlay::Colors { sel: menu::SAVE_ROW, ch: 0 }),
                    Key::Named(NamedKey::Enter) => {
                        if !menu::save_theme(&mut self.config, &name) {
                            return Some(Overlay::SaveTheme(name));
                        }
                        self.config.save();
                        return Some(Overlay::Colors { sel: menu::SAVE_ROW, ch: 0 });
                    }
                    Key::Named(NamedKey::Backspace) => {
                        name.pop();
                    }
                    Key::Named(NamedKey::Space) => name.push(' '),
                    Key::Character(c) if !self.modifiers.control_key() => name.push_str(c),
                    _ => {}
                }
                // Counted in chars: a byte cap could cut an accented letter in half.
                Some(Overlay::SaveTheme(name.chars().take(menu::NAME_MAX).collect()))
            }
            Overlay::Keys { sel, capture: true } => {
                match (named, chord) {
                    (Some(NamedKey::Escape), _) => {}
                    (_, Some(c)) => {
                        keys::rebind(&mut self.config.keys, keys::ACTIONS[sel].0, &c);
                        self.config.save();
                    }
                    // Bare modifier: still waiting for the real key.
                    (_, None) => return Some(Overlay::Keys { sel, capture: true }),
                }
                Some(Overlay::Keys { sel, capture: false })
            }
            Overlay::Keys { sel, .. } => {
                let n = keys::ACTIONS.len();
                match named {
                    Some(NamedKey::ArrowUp) => Some(Overlay::Keys { sel: (sel + n - 1) % n, capture: false }),
                    Some(NamedKey::ArrowDown) => Some(Overlay::Keys { sel: (sel + 1) % n, capture: false }),
                    Some(NamedKey::Enter) => Some(Overlay::Keys { sel, capture: true }),
                    Some(NamedKey::Delete | NamedKey::Backspace) => {
                        let (id, _, default) = keys::ACTIONS[sel];
                        keys::rebind(&mut self.config.keys, id, default);
                        self.config.save();
                        Some(Overlay::Keys { sel, capture: false })
                    }
                    Some(NamedKey::Escape) => Some(Overlay::Settings(menu::KEYS_ITEM)),
                    _ => Some(Overlay::Keys { sel, capture: false }),
                }
            }
            Overlay::Panel(sel) => {
                let n = menu::panel_lines(&self.config).len();
                match named {
                    Some(NamedKey::ArrowUp) => return Some(Overlay::Panel((sel + n - 1) % n)),
                    Some(NamedKey::ArrowDown) => return Some(Overlay::Panel((sel + 1) % n)),
                    Some(NamedKey::Escape) => return Some(Overlay::Settings(menu::PANEL_ITEM)),
                    Some(NamedKey::Enter | NamedKey::Space | NamedKey::ArrowRight) if sel == n - 1 => return Some(Overlay::AddMedia(String::new())),
                    Some(k @ (NamedKey::Enter | NamedKey::Space | NamedKey::ArrowLeft | NamedKey::ArrowRight)) => {
                        menu::panel_adjust(&mut self.config, sel, if k == NamedKey::ArrowLeft { -1 } else { 1 });
                    }
                    Some(NamedKey::Delete | NamedKey::Backspace) => {
                        let Some(i) = menu::panel_media(&self.config, sel) else { return Some(Overlay::Panel(sel)) };
                        self.config.panel.media.remove(i);
                    }
                    _ => return Some(Overlay::Panel(sel)),
                }
                self.config.save();
                self.apply_config();
                Some(Overlay::Panel(sel))
            }
            Overlay::AddMedia(mut path) => {
                match key {
                    _ if action == Some("paste") => {
                        let text = self.clipboard.as_mut().and_then(|cb| cb.get_text().ok()).unwrap_or_default();
                        path.push_str(text.lines().next().unwrap_or("").trim());
                    }
                    Key::Named(NamedKey::Escape) => return Some(Overlay::Panel(0)),
                    Key::Named(NamedKey::Enter) => {
                        let file = panel::media_path(&path);
                        if !file.is_file() {
                            return Some(Overlay::AddMedia(path));
                        }
                        self.config.panel.media.push(file.to_string_lossy().into_owned());
                        self.config.save();
                        self.apply_config();
                        return Some(Overlay::Panel(0));
                    }
                    Key::Named(NamedKey::Backspace) => {
                        path.pop();
                    }
                    Key::Named(NamedKey::Space) => path.push(' '),
                    Key::Character(c) if !self.modifiers.control_key() => path.push_str(c),
                    _ => {}
                }
                Some(Overlay::AddMedia(path))
            }
            Overlay::Context { block, sel, pos } => {
                let n = self.context_items(block).len().max(1);
                match named {
                    Some(NamedKey::Escape) => None,
                    Some(NamedKey::ArrowUp) => Some(Overlay::Context { block, sel: (sel + n - 1) % n, pos }),
                    Some(NamedKey::ArrowDown) => Some(Overlay::Context { block, sel: (sel + 1) % n, pos }),
                    _ => Some(Overlay::Context { block, sel, pos }),
                }
            }
            Overlay::History { mut query, sel } => {
                let count = self.history(&query).len();
                match key {
                    Key::Named(NamedKey::Escape) => return None,
                    Key::Named(NamedKey::ArrowUp) => return Some(Overlay::History { query, sel: sel.saturating_sub(1) }),
                    Key::Named(NamedKey::ArrowDown) => return Some(Overlay::History { query, sel: (sel + 1).min(count.saturating_sub(1)) }),
                    Key::Named(k @ (NamedKey::Enter | NamedKey::Tab)) => {
                        let cmd = self.history(&query).get(sel)?.0.to_string();
                        let s = self.tab();
                        s.terminal.selected_block = None;
                        s.terminal.snap_to_bottom();
                        let run = if *k == NamedKey::Enter { "\r" } else { "" };
                        let _ = s.writer.write_all(format!("{cmd}{run}").as_bytes());
                        return None;
                    }
                    Key::Named(NamedKey::Backspace) => {
                        query.pop();
                    }
                    Key::Named(NamedKey::Space) => query.push(' '),
                    Key::Character(c) if !self.modifiers.control_key() => query.push_str(c),
                    _ => return Some(Overlay::History { query, sel }),
                }
                Some(Overlay::History { query, sel: 0 })
            }
        }
    }

    /// Search bar input: typing edits the query, Enter/↑ go to older matches, Shift+Enter/↓ newer.
    fn handle_search_key(&mut self, key: &Key) {
        let (shift, ctrl) = (self.modifiers.shift_key(), self.modifiers.control_key());
        let t = &mut self.tab().terminal;
        let Some(search) = t.search.as_mut() else { return };
        match key {
            Key::Named(NamedKey::Escape) => {
                t.search = None;
                t.refresh_view();
            }
            Key::Named(NamedKey::Enter) => t.search_step(if shift { 1 } else { -1 }),
            Key::Named(NamedKey::ArrowUp) => t.search_step(-1),
            Key::Named(NamedKey::ArrowDown) => t.search_step(1),
            Key::Named(NamedKey::Backspace) => {
                search.query.pop();
                t.search_refresh();
            }
            Key::Named(NamedKey::Space) => {
                search.query.push(' ');
                t.search_refresh();
            }
            Key::Character(c) if !ctrl => {
                search.query.push_str(c);
                t.search_refresh();
            }
            _ => {}
        }
    }

    fn set_clipboard(&mut self, text: String) {
        if let (false, Some(cb)) = (text.is_empty(), &mut self.clipboard) {
            let _ = cb.set_text(text);
        }
    }

    /// Runs a rebindable action (see `keys::ACTIONS`). Returns false when it doesn't apply now,
    /// so the key still reaches the shell.
    fn run_action(&mut self, action: &str, event_loop: &ActiveEventLoop) -> bool {
        let n = self.sessions.len();
        match action {
            "settings" => self.overlay = Some(Overlay::Settings(0)),
            "history" => self.overlay = Some(Overlay::History { query: String::new(), sel: 0 }),
            "hints" => {
                let mut targets = self.sessions[self.active].terminal.hint_targets();
                let labels = hint_labels(targets.len());
                targets.truncate(labels.len());
                self.hints = (!targets.is_empty()).then_some(Hints { targets, labels, typed: String::new() });
            }
            "new_tab" => self.new_tab(),
            "close_tab" => self.remove_tab(self.active, event_loop),
            "next_tab" => self.switch_tab((self.active + 1) % n),
            "prev_tab" => self.switch_tab((self.active + n - 1) % n),
            "copy" => {
                let t = &self.sessions[self.active].terminal;
                // No text selected: a selected block copies its whole output, Warp-style.
                let text = if t.selection.is_some() { t.selection_text() } else { t.selected_block.map(|id| t.block_output(id)).unwrap_or_default() };
                self.set_clipboard(text);
            }
            "copy_output" => {
                let t = &self.sessions[self.active].terminal;
                let Some(id) = t.selected_block else { return false };
                let text = t.block_output(id);
                self.set_clipboard(text);
            }
            "paste" => {
                if let Some(text) = self.clipboard.as_mut().and_then(|cb| cb.get_text().ok()) {
                    let s = self.tab();
                    paste(&text, &mut s.terminal, &mut s.writer);
                }
            }
            "search" | "filter" => {
                let t = &mut self.tab().terminal;
                if t.search.is_some() {
                    t.search = None;
                } else {
                    let mut filter = None;
                    if action == "filter" {
                        if t.selected_block.is_none() {
                            t.select_block(-1);
                        }
                        let Some(id) = t.selected_block else { return true };
                        filter = Some(id);
                    }
                    t.search = Some(Search { filter, ..Search::default() });
                }
                t.refresh_view();
            }
            "fold" => {
                let t = &mut self.tab().terminal;
                if t.selected_block.is_none() {
                    t.select_block(-1);
                }
                if let Some(id) = t.selected_block {
                    t.toggle_fold(id);
                }
            }
            "block_prev" => self.tab().terminal.select_block(-1),
            "block_next" => self.tab().terminal.select_block(1),
            "copy_command" | "rerun" => {
                let s = &mut self.sessions[self.active];
                let Some(id) = s.terminal.selected_block else { return false };
                let command = s.terminal.commands.get(&id).map(|c| c.command.clone()).unwrap_or_default();
                if action == "copy_command" {
                    self.set_clipboard(command);
                } else if !command.is_empty() {
                    s.terminal.selected_block = None;
                    s.terminal.snap_to_bottom();
                    let _ = s.writer.write_all(format!("{command}\r").as_bytes());
                }
            }
            "nav_mode" => {
                self.app_mode = match self.app_mode {
                    AppMode::Terminal => AppMode::Navigation,
                    AppMode::Navigation => AppMode::Terminal,
                };
            }
            // Per-run like zoom; the settings menu is what persists it.
            "panel" => {
                self.config.panel.show = !self.config.panel.show;
                self.apply_config();
            }
            // Zoom is per-run; the settings menu is what persists a size.
            "zoom_in" | "zoom_out" | "zoom_reset" => {
                self.config.font.size = match action {
                    "zoom_out" => (self.config.font.size - 1.0).max(8.0),
                    "zoom_reset" => self.base_font_size,
                    _ => (self.config.font.size + 1.0).min(40.0),
                };
                self.apply_config();
            }
            _ => return false,
        }
        true
    }

    /// Non-rebindable keys: Alt+1..9 tabs and block focus (Esc drops it, typing returns to the prompt).
    fn handle_fixed_key(&mut self, key: &Key) -> bool {
        let m = self.modifiers;
        if let Key::Character(c) = key
            && let Some(d) = c.parse::<usize>().ok().filter(|d| m.alt_key() && !m.control_key() && (1..=9).contains(d))
        {
            self.switch_tab(d - 1);
            return true;
        }
        let t = &mut self.tab().terminal;
        if t.selected_block.is_none() || matches!(key, Key::Named(NamedKey::Shift | NamedKey::Control | NamedKey::Alt | NamedKey::Super)) {
            return false;
        }
        t.selected_block = None;
        matches!(key, Key::Named(NamedKey::Escape))
    }

    fn mouse_cell(&self) -> Option<(usize, usize)> {
        let rs = self.render_state.as_ref()?;
        // The panel isn't part of the grid, but a drag that started in the grid may cross it.
        if rs.over_panel(self.mouse_pos.x, self.mouse_pos.y) && !self.selecting && self.mouse_held.is_none() {
            return None;
        }
        let (row, col) = rs.cell_at(self.mouse_pos.x, self.mouse_pos.y);
        let t = &self.sessions.get(self.active)?.terminal;
        Some((row.min(t.rows - 1), col.min(t.cols - 1)))
    }

    fn spawn_detached(program: &str, args: &[&str]) {
        match std::process::Command::new(program).args(args).spawn() {
            // Reap it so it doesn't linger as a zombie.
            Ok(mut child) => {
                thread::spawn(move || child.wait());
            }
            Err(e) => eprintln!("kterm: {program}: {e}"),
        }
    }
}

impl ApplicationHandler<AppEvent> for KTermApp {
    fn new_events(&mut self, _event_loop: &ActiveEventLoop, cause: StartCause) {
        if let StartCause::ResumeTimeReached { .. } = cause {
            self.redraw();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: AppEvent) {
        match event {
            // Wayland can't hide, raise or focus a window: close it and open a new one, which lands
            // focused on the current workspace. Sessions live outside the window, so shells survive.
            AppEvent::Toggle if event_loop.is_wayland() => {
                let hide = self.visible && self.focused;
                self.render_state = None;
                self.window = None;
                // The closed window never reports these being released.
                self.modifiers = ModifiersState::default();
                self.mouse_held = None;
                self.selecting = false;
                self.focused = false;
                self.visible = !hide && self.open_window(event_loop);
                // The new renderer has no textures, so the players must send their frames again.
                self.panel_run = None;
                self.sync_panel();
            }
            AppEvent::Toggle => {
                let Some(w) = self.window.clone() else { return };
                if self.visible && self.focused {
                    w.set_visible(false);
                    self.visible = false;
                } else {
                    w.set_visible(true);
                    self.visible = true;
                    if self.config.ui.quake {
                        // Follow the monitor the window reappears on.
                        self.apply_window_mode();
                    }
                    w.focus_window();
                }
                self.sync_panel();
            }
            AppEvent::ConfigChanged => {
                if let Some(config) = KtermConfig::reload() {
                    self.base_font_size = config.font.size;
                    self.config = config;
                    self.apply_config();
                    self.redraw();
                }
            }
            AppEvent::PanelInfo(info) => {
                self.panel_info.update(info);
                self.redraw();
            }
            AppEvent::PanelFrame(run, slot, frame) => {
                let current = self.panel_run.as_ref().is_some_and(|(r, _)| Weak::ptr_eq(&run, &Arc::downgrade(r)));
                if let (true, Some(rs)) = (current, &mut self.render_state) {
                    rs.set_panel_frame(slot, &frame);
                    self.redraw();
                }
            }
            AppEvent::ShellExited(id) => {
                if let Some(i) = self.sessions.iter().position(|s| s.id == id) {
                    self.remove_tab(i, event_loop);
                }
            }
            AppEvent::Wakeup(id) => {
                let active_id = self.sessions[self.active].id;
                let focused = self.focused;
                let Some(s) = self.sessions.iter_mut().find(|s| s.id == id) else { return };
                let data = std::mem::take(&mut *s.pty_buffer.lock().unwrap());
                if data.is_empty() {
                    return;
                }
                s.parser.advance(&mut s.terminal, &data);
                for (primary, text) in s.terminal.clipboard_writes.drain(..) {
                    let Some(cb) = &mut self.clipboard else { continue };
                    let _ = if primary { cb.set().clipboard(LinuxClipboardKind::Primary).text(text) } else { cb.set_text(text) };
                }
                if !s.terminal.responses.is_empty() {
                    let _ = s.writer.write_all(&std::mem::take(&mut s.terminal.responses));
                }
                let mut label_changed = false;
                if let Some(title) = s.terminal.title.take() {
                    s.title = Some(title);
                    label_changed = true;
                }
                if let Some(meta) = s.terminal.finished.take().and_then(|c| s.terminal.commands.get(&c)) {
                    let code = meta.exit.unwrap_or(0);
                    if id != active_id {
                        s.notify = Some(code);
                        label_changed = true;
                    }
                    if meta.duration.is_some_and(|d| d >= LONG_COMMAND) && (!focused || id != active_id) {
                        let status = if code == 0 { "✓ terminado".to_string() } else { format!("✗ falló ({code})") };
                        let body = format!("{}  ·  {:.0}s", meta.command, meta.duration.unwrap_or_default().as_secs_f32());
                        Self::spawn_detached("notify-send", &["-a", "k-term", &format!("k-term: {status}"), &body]);
                    }
                }
                // Background tabs only repaint when their tab label changes.
                if id == active_id || label_changed {
                    self.sync_title();
                    self.redraw();
                }
            }
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        if !self.open_window(event_loop) {
            event_loop.exit();
            return;
        }
        self.sync_panel();
        self.new_tab();
        if self.sessions.is_empty() {
            event_loop.exit();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, window_id: WindowId, event: WindowEvent) {
        // Late events from a window that toggle already closed must not reach the new one.
        if self.sessions.is_empty() || self.window.as_ref().is_none_or(|w| w.id() != window_id) {
            return;
        }
        match event {
            WindowEvent::Resized(physical_size) => {
                if physical_size.width == 0 || physical_size.height == 0 {
                    return;
                }
                if let Some(render_state) = &mut self.render_state {
                    render_state.resize(physical_size);
                }
                self.sync_grid_size();
                self.redraw();
            }

            WindowEvent::MouseWheel { delta, .. } => {
                let amount = match delta {
                    MouseScrollDelta::LineDelta(_x, y) => y as f64 * 3.0,
                    MouseScrollDelta::PixelDelta(pos) => pos.y / 15.0,
                };
                // Wayland touchpads send a few pixels per event; rounding each one lost slow scrolls.
                if amount * self.scroll_rest < 0.0 {
                    self.scroll_rest = 0.0;
                }
                self.scroll_rest += amount;
                let lines = self.scroll_rest.trunc() as isize;
                self.scroll_rest -= lines as f64;
                if lines == 0 {
                    return;
                }
                let button = if lines > 0 { 64 } else { 65 };
                if (0..lines.unsigned_abs()).all(|_| self.report_mouse(button, true, false)) {
                    return;
                }
                let s = self.tab();
                if s.terminal.use_alt_screen {
                    // Alternate-scroll: TUIs without mouse support (less, man, git log) get arrow keys.
                    let prefix = if s.terminal.app_cursor { "\x1bO" } else { "\x1b[" };
                    let key = if lines > 0 { 'A' } else { 'B' };
                    let _ = s.writer.write_all(format!("{prefix}{key}").repeat(lines.unsigned_abs()).as_bytes());
                } else {
                    s.terminal.selection = None;
                    s.terminal.scroll(lines);
                    self.redraw();
                }
            }

            WindowEvent::CursorMoved { position, .. } => {
                self.mouse_pos = position;
                let row = self.render_state.as_ref().and_then(|r| r.menu_row_at(position.x, position.y));
                if let (Some(Overlay::Context { sel, .. }), Some(i)) = (&mut self.overlay, row)
                    && *sel != i
                {
                    *sel = i;
                    self.redraw();
                }
                let hover = self.mouse_cell().and_then(|(r, _)| self.sessions[self.active].terminal.block_at(r));
                if hover != self.hover_block {
                    self.hover_block = hover;
                    self.redraw();
                }
                if let Some(b) = self.mouse_held {
                    self.report_mouse(b, true, true);
                } else if self.tab().terminal.mouse_mode == 1003 {
                    self.report_mouse(3, true, true);
                }
                if self.selecting {
                    let cell = self.mouse_cell();
                    let t = &mut self.tab().terminal;
                    if let (Some(cell), Some((start, _))) = (cell, t.selection) {
                        t.selection = Some((start, cell));
                        self.redraw();
                    }
                }
            }

            WindowEvent::MouseInput { state, button, .. } => {
                let pressed = state == ElementState::Pressed;
                let (px, py) = (self.mouse_pos.x, self.mouse_pos.y);
                // Any press closes the popup; a left press on one of its lines also runs it.
                if let Some(&Overlay::Context { block, .. }) = self.overlay.as_ref() {
                    if pressed {
                        self.overlay = None;
                        let row = self.render_state.as_ref().and_then(|r| r.menu_row_at(px, py));
                        if let (MouseButton::Left, Some(a)) = (button, row.and_then(|i| self.context_items(block).get(i).copied())) {
                            self.run_on_block(block, a, event_loop);
                        }
                        self.redraw();
                    }
                    return;
                }
                let button_hit = self.render_state.as_ref().filter(|_| self.overlay.is_none()).and_then(|r| r.block_button_at(px, py));
                if let (true, MouseButton::Left, Some((id, a))) = (pressed, button, button_hit) {
                    self.run_on_block(Some(id), a, event_loop);
                    return;
                }
                let tab_hit = self.render_state.as_ref().and_then(|r| r.tab_at(self.mouse_pos.x, self.mouse_pos.y));
                if let (true, MouseButton::Left, Some(i)) = (pressed, button, tab_hit) {
                    self.switch_tab(i);
                    return;
                }
                let code = match button {
                    MouseButton::Left => 0,
                    MouseButton::Middle => 1,
                    MouseButton::Right => 2,
                    _ => return,
                };
                if pressed && code == 0 && self.modifiers.control_key() {
                    if let Some(url) = self.mouse_cell().and_then(|(r, c)| self.tab().terminal.url_at(r, c)) {
                        Self::spawn_detached("xdg-open", &[&url]);
                        return;
                    }
                }
                if self.report_mouse(code, pressed, false) {
                    self.mouse_held = pressed.then_some(code);
                    return;
                }
                if code == 1 {
                    // X11 convention: middle click pastes the PRIMARY selection.
                    let text = self.clipboard.as_mut().and_then(|cb| cb.get().clipboard(LinuxClipboardKind::Primary).text().ok());
                    if let (true, Some(text)) = (pressed, text) {
                        let s = self.tab();
                        paste(&text, &mut s.terminal, &mut s.writer);
                    }
                    return;
                }
                if code == 2 {
                    if pressed {
                        let block = self.mouse_cell().and_then(|(r, _)| self.sessions[self.active].terminal.block_at(r));
                        self.run_on_block(block, "menu", event_loop);
                    }
                    return;
                }
                if code != 0 {
                    return;
                }
                let Some(cell) = self.mouse_cell() else { return };
                self.selecting = pressed;
                if pressed {
                    let now = Instant::now();
                    let repeat = self.last_click.is_some_and(|(t, c)| c == cell && now - t < Duration::from_millis(400));
                    self.click_count = if repeat { self.click_count % 3 + 1 } else { 1 };
                    self.last_click = Some((now, cell));
                }
                let count = self.click_count;
                let t = &mut self.tab().terminal;
                if pressed {
                    let (row, col) = cell;
                    t.selection = match count {
                        2 => t.word_at(row, col).map(|(a, b)| ((row, a), (row, b - 1))).or(Some((cell, cell))),
                        3 => Some(((row, 0), (row, t.cols - 1))),
                        _ => Some((cell, cell)),
                    };
                } else if count == 1 && t.selection.is_some_and(|(a, b)| a == b) {
                    t.selection = None;
                    if let Some((id, _)) = t.folded_at(cell.0) {
                        t.toggle_fold(id);
                    } else {
                        // A plain click (no drag) toggles selection of the block under it, Warp-style.
                        let id = t.block_at(cell.0);
                        t.selected_block = if t.selected_block == id { None } else { id };
                    }
                } else {
                    let text = t.selection_text();
                    if let (false, Some(cb)) = (text.is_empty(), &mut self.clipboard) {
                        let _ = cb.set().clipboard(LinuxClipboardKind::Primary).text(text);
                    }
                }
                self.redraw();
            }

            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(rs) = &mut self.render_state {
                    rs.set_scale(scale_factor as f32);
                }
                self.sync_grid_size();
                self.redraw();
            }
            WindowEvent::KeyboardInput { event, is_synthetic, .. } => {
                // X11 replays keys still held on focus gain (the "3" of Super+3 when switching back
                // to this desktop); they were never typed here. Super chords aren't terminal input either.
                if event.state != ElementState::Pressed || is_synthetic {
                    return;
                }
                let chord = keys::chord(&event.logical_key, self.modifiers);
                let action = chord.as_deref().and_then(|c| keys::action(&self.config.keys, c));
                if let (Some(&Overlay::Context { block, sel, .. }), Key::Named(NamedKey::Enter)) = (self.overlay.as_ref(), &event.logical_key) {
                    self.overlay = None;
                    if let Some(a) = self.context_items(block).get(sel).copied() {
                        self.run_on_block(block, a, event_loop);
                    }
                } else if let Some(overlay) = self.overlay.take() {
                    self.overlay = self.handle_overlay_key(overlay, &event.logical_key, chord, action);
                } else if self.hints.is_some() {
                    self.handle_hint_key(&event.logical_key);
                } else if self.tab().terminal.search.is_some() && action.is_none() {
                    self.handle_search_key(&event.logical_key);
                } else if !action.is_some_and(|a| self.run_action(a, event_loop)) && !self.handle_fixed_key(&event.logical_key) && !self.sessions.is_empty() && !self.modifiers.super_key() {
                    let s = &mut self.sessions[self.active];
                    handle_keypress(&event, &self.modifiers, &mut s.terminal, &mut s.writer, &self.app_mode);
                }
                self.redraw();
            }
            WindowEvent::Focused(focused) => self.focused = focused,
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
            }
            WindowEvent::RedrawRequested => {
                // Mid synchronized update: keep the last frame instead of showing half a redraw.
                if self.sessions[self.active].terminal.synced.is_some_and(|t| t.elapsed() < SYNC_TIMEOUT) {
                    return;
                }
                let menu = self.menu_view();
                let panel = panel::view(&self.config.panel, &self.panel_info);
                let labels: Vec<String> = self.sessions.iter().enumerate().map(|(i, s)| s.label(i)).collect();
                let Some(render_state) = &mut self.render_state else { return };
                let hints: Vec<(usize, usize, &str)> = self.hints.iter().flat_map(|h| {
                    h.targets.iter().zip(&h.labels).filter(|(_, l)| l.starts_with(&h.typed)).map(|(t, l)| (t.0, t.1, &l[h.typed.len()..]))
                }).collect();
                let chrome = Chrome { menu, tabs: &labels, active_tab: self.active, hints: &hints, hover_block: self.hover_block, panel };
                match render_state.render(&mut self.sessions[self.active].terminal, &chrome) {
                    // The cursor trail is mid-flight: next vsync draws its next step.
                    Ok(_) if render_state.animating => self.redraw(),
                    Ok(_) => {}
                    Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                        let size = render_state.size;
                        render_state.reconfigure(size);
                        // Wayland sends no follow-up event, so the dropped frame must be asked for again.
                        self.redraw();
                    }
                    Err(wgpu::SurfaceError::OutOfMemory) => event_loop.exit(),
                    Err(e) => eprintln!("{:?}", e),
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let Some(s) = self.sessions.get(self.active) else { return };
        let now = Instant::now();
        let mut wake: Option<Instant> = None;
        let mut at = |t: Instant| wake = Some(wake.map_or(t, |w| w.min(t)));
        // Running-command timers in block footers also need the periodic tick.
        let running = s.terminal.commands.values().any(|m| m.started.is_some() && m.exit.is_none());
        if (s.terminal.cursor_blink && !s.terminal.hide_cursor) || running {
            // Wake exactly at the next blink phase instead of redrawing every vsync.
            let ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
            at(now + Duration::from_millis(500 - ms % 500));
        }
        // ~30 fps is plenty for a slow band and costs half of following vsync.
        let pulsing = running && self.config.ui.blocks && self.config.ui.block_anim == BlockAnim::Pulse;
        if (self.config.ui.crt_roll || pulsing) && self.visible {
            at(now + Duration::from_millis(33));
        }
        // Paint the held frame once the sync timeout runs out; past it frames flow normally.
        if let Some(t) = s.terminal.synced.map(|t| t + SYNC_TIMEOUT).filter(|&t| t > now) {
            at(t);
        }
        event_loop.set_control_flow(wake.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }
}

pub fn run() -> Result<()> {
    // With an instance running, --toggle just tells it to show/hide; otherwise start normally.
    if std::env::args().any(|a| a == "--toggle") && UnixStream::connect(socket_path()).and_then(|mut s| s.write_all(b"toggle")).is_ok() {
        return Ok(());
    }
    let config = KtermConfig::load();
    let event_loop = EventLoop::<AppEvent>::with_user_event().build()?;
    let proxy = event_loop.create_proxy();
    spawn_control_socket(proxy.clone());
    spawn_config_watcher(proxy.clone());
    let mut app = KTermApp {
        // The first tab opens in `resumed`, once the window gives the PTY its pixel size.
        sessions: Vec::new(),
        active: 0,
        next_id: 0,
        proxy,
        app_mode: AppMode::Terminal,
        modifiers: ModifiersState::default(),
        clipboard: Clipboard::new().ok(),
        mouse_pos: PhysicalPosition::new(0.0, 0.0),
        selecting: false,
        last_click: None,
        click_count: 0,
        mouse_held: None,
        scroll_rest: 0.0,
        overlay: None,
        hints: None,
        focused: true,
        visible: true,
        quake_applied: false,
        base_font_size: config.font.size,
        config,
        window: None,
        render_state: None,
        hover_block: None,
        panel_info: panel::Info::default(),
        panel_run: None,
    };

    event_loop.run_app(&mut app)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::hint_labels;

    #[test]
    fn hint_labels_are_prefix_free() {
        assert_eq!(hint_labels(3), ["a", "s", "d"]);
        let many = hint_labels(30);
        assert!(many.iter().all(|l| l.len() == 2) && many[0] == "aa" && many[29] == "sf");
    }
}
