//! Kitty graphics protocol (`ESC _ G <keys> ; <base64> ESC \`): transmit, put, delete, query.
//! Placements live in `Row::imgs`, so scrolling, scrollback eviction and clears move or drop
//! them together with the text, with no separate position bookkeeping.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use super::grid::ImgFrag;
use super::state::{base64_decode, Terminal};

/// Total decoded RGBA kept per terminal, as kitty does; oldest images are evicted past it.
const QUOTA: usize = 320 << 20;
/// One APC string; the protocol splits payloads into 4 KB chunks, so this only stops floods.
const APC_MAX: usize = 4 << 20;

/// Unique across tabs, so the renderer's texture cache can't confuse two tabs' image 1.
static NEXT_KEY: AtomicU64 = AtomicU64::new(1);

pub struct Image {
    pub key: u64,
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

pub struct Placement {
    pub image: u32,
    id: u32,
    /// Display size in cells; fractional so a native-size image keeps its pixels after zoom.
    pub cols: f32,
    pub rows: f32,
    /// Source rectangle as uv: (u0, v0, u1, v1).
    pub src: [f32; 4],
    pub z: i32,
}

#[derive(Default)]
pub struct Graphics {
    pub images: HashMap<u32, Image>,
    pub placements: HashMap<u32, Placement>,
    /// Image number (`I`) -> id of the newest image sent with it.
    numbers: HashMap<u32, u32>,
    next_slot: u32,
    next_id: u32,
    bytes: usize,
    /// A chunked (`m=1`) transmission in progress: its first chunk's keys and the data so far.
    upload: Option<(Cmd, Vec<u8>)>,
}

#[derive(Clone)]
struct Cmd {
    a: u8,
    t: u8,
    f: u32,
    o: u8,
    s: u32,
    v: u32,
    i: u32,
    n: u32,
    p: u32,
    m: bool,
    q: u32,
    c: u32,
    r: u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    z: i32,
    stay: bool,
    d: u8,
    size: usize,
    offset: usize,
}

impl Cmd {
    fn parse(keys: &[u8]) -> Self {
        let mut c = Cmd {
            a: b't', t: b'd', f: 32, o: 0, s: 0, v: 0, i: 0, n: 0, p: 0, m: false, q: 0, c: 0, r: 0,
            x: 0, y: 0, w: 0, h: 0, z: 0, stay: false, d: b'a', size: 0, offset: 0,
        };
        for kv in keys.split(|&b| b == b',') {
            let [k, b'=', val @ ..] = kv else { continue };
            let ch = val.first().copied().unwrap_or(0);
            let num = std::str::from_utf8(val).ok().and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
            let u = num.clamp(0, u32::MAX as i64) as u32;
            match k {
                b'a' => c.a = ch,
                b't' => c.t = ch,
                b'f' => c.f = u,
                b'o' => c.o = ch,
                b's' => c.s = u,
                b'v' => c.v = u,
                b'i' => c.i = u,
                b'I' => c.n = u,
                b'p' => c.p = u,
                b'm' => c.m = u == 1,
                b'q' => c.q = u,
                b'c' => c.c = u,
                b'r' => c.r = u,
                b'x' => c.x = u,
                b'y' => c.y = u,
                b'w' => c.w = u,
                b'h' => c.h = u,
                b'z' => c.z = num.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
                b'C' => c.stay = u == 1,
                b'd' => c.d = ch,
                b'S' => c.size = u as usize,
                b'O' => c.offset = u as usize,
                _ => {}
            }
        }
        c
    }
}

type Res = Result<(), &'static str>;

impl Terminal {
    /// Body of an APC string that started with `G` (the `G` stripped).
    pub fn graphics_command(&mut self, body: &[u8]) {
        self.dirty = true;
        let (keys, payload) = match body.iter().position(|&b| b == b';') {
            Some(i) => (&body[..i], &body[i + 1..]),
            None => (body, &[][..]),
        };
        let cmd = Cmd::parse(keys);
        // Each chunk is valid base64 on its own (sizes are multiples of 4), so decode as we go.
        let data = base64_decode(payload);

        if let Some((first, mut buf)) = self.gfx.upload.take() {
            if first.a == FAILED {
                if cmd.m { self.gfx.upload = Some((first, buf)); }
                return;
            }
            match data {
                Some(d) if buf.len() + d.len() <= QUOTA => buf.extend_from_slice(&d),
                _ => {
                    self.respond(&first, Err("EINVAL:bad or oversized data"));
                    // Swallow the rest of this upload: later chunks would otherwise parse as new commands.
                    if cmd.m { self.gfx.upload = Some((Cmd { a: FAILED, ..first }, Vec::new())); }
                    return;
                }
            }
            if cmd.m { self.gfx.upload = Some((first, buf)); } else { self.finish(first, buf); }
            return;
        }

        let Some(data) = data else { return self.respond(&cmd, Err("EINVAL:bad base64")) };
        if cmd.m {
            self.gfx.upload = Some((cmd, data));
        } else {
            self.finish(cmd, data);
        }
    }

    fn finish(&mut self, mut cmd: Cmd, data: Vec<u8>) {
        let res = match cmd.a {
            b't' | b'T' | b'q' => self.transmit(&mut cmd, data),
            b'p' => self.put(&mut cmd),
            b'd' => return self.delete(&cmd),
            _ => Err("EINVAL:unknown action"),
        };
        self.respond(&cmd, res);
    }

    fn respond(&mut self, cmd: &Cmd, res: Res) {
        // No id and no number: the client asked for no reply.
        if (cmd.i == 0 && cmd.n == 0) || cmd.q >= 2 || (res.is_ok() && cmd.q == 1) {
            return;
        }
        let mut s = format!("\x1b_Gi={}", cmd.i);
        if cmd.n != 0 { s += &format!(",I={}", cmd.n); }
        if cmd.p != 0 { s += &format!(",p={}", cmd.p); }
        s += &format!(";{}\x1b\\", res.err().unwrap_or("OK"));
        self.responses.extend_from_slice(s.as_bytes());
    }

    fn transmit(&mut self, cmd: &mut Cmd, data: Vec<u8>) -> Res {
        let raw = match cmd.t {
            b'd' => data,
            b'f' | b't' => read_file(&data, cmd.t == b't', cmd.offset, cmd.size)?,
            _ => return Err("EINVAL:transmission medium not supported"),
        };
        let raw = match cmd.o {
            0 => raw,
            b'z' => miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&raw, QUOTA).map_err(|_| "EINVAL:bad zlib data")?,
            _ => return Err("EINVAL:unknown compression"),
        };
        let (w, h, rgba) = decode(cmd, raw)?;
        if cmd.a == b'q' {
            return Ok(());
        }

        if cmd.i == 0 {
            // Unnamed or number-only images get an id the client never sends, so they can't clash.
            loop {
                self.gfx.next_id = self.gfx.next_id.wrapping_add(1) | 0x8000_0000;
                if !self.gfx.images.contains_key(&self.gfx.next_id) { break; }
            }
            if cmd.n != 0 {
                self.gfx.numbers.insert(cmd.n, self.gfx.next_id);
            }
            cmd.i = self.gfx.next_id;
        }
        let id = cmd.i;
        self.remove_image(id);
        self.gfx.bytes += rgba.len();
        self.gfx.images.insert(id, Image { key: NEXT_KEY.fetch_add(1, Ordering::Relaxed), w, h, rgba });
        while self.gfx.bytes > QUOTA {
            let Some(old) = self.gfx.images.iter().filter(|e| *e.0 != id).min_by_key(|e| e.1.key).map(|e| *e.0) else { break };
            self.remove_image(old);
        }
        // The reply names only what the client sent: an assigned id stays internal for number-only uploads.
        let reply_id = if cmd.n != 0 && id & 0x8000_0000 != 0 { 0 } else { id };
        let res = if cmd.a == b'T' { self.put(cmd) } else { Ok(()) };
        cmd.i = reply_id;
        res
    }

    fn put(&mut self, cmd: &mut Cmd) -> Res {
        if cmd.i == 0 && cmd.n != 0 {
            cmd.i = *self.gfx.numbers.get(&cmd.n).ok_or("ENOENT:no image with that number")?;
        }
        let img = self.gfx.images.get(&cmd.i).ok_or("ENOENT:no such image")?;
        let (iw, ih) = (img.w as f32, img.h as f32);
        let x = (cmd.x as f32).min(iw);
        let y = (cmd.y as f32).min(ih);
        let sw = if cmd.w == 0 { iw - x } else { (cmd.w as f32).min(iw - x) };
        let sh = if cmd.h == 0 { ih - y } else { (cmd.h as f32).min(ih - y) };
        if sw <= 0.0 || sh <= 0.0 {
            return Err("EINVAL:empty source rectangle");
        }
        let (cw, ch) = self.cell_px;
        let (cols, rows) = match (cmd.c, cmd.r) {
            (0, 0) => (sw / cw, sh / ch),
            (c, 0) => (c as f32, c as f32 * cw * sh / sw / ch),
            (0, r) => (r as f32 * ch * sw / sh / cw, r as f32),
            (c, r) => (c as f32, r as f32),
        };
        let src = [x / iw, y / ih, (x + sw) / iw, (y + sh) / ih];

        let (image, pid) = (cmd.i, cmd.p);
        if pid != 0 {
            self.drop_placements(|p| p.image == image && p.id == pid);
        }
        self.gfx.next_slot = self.gfx.next_slot.wrapping_add(1);
        let slot = self.gfx.next_slot;
        self.gfx.placements.insert(slot, Placement { image, id: pid, cols, rows, src, z: cmd.z });

        // Rows past the screen edge would be lost anyway; this also bounds a hostile r=4e9.
        let n_rows = (rows.ceil() as usize).clamp(1, self.rows * 4);
        let col = self.screen().cursor_x;
        let frag = |r: usize| ImgFrag { slot, col: col.min(u16::MAX as usize) as u16, row: r.min(u16::MAX as usize) as u16 };
        if cmd.stay {
            // An overlay (icat --place) on rows that already belong to other blocks: leave their tags alone.
            let (cy, rows) = (self.screen().cursor_y, self.rows);
            for r in 0..n_rows.min(rows - cy) {
                self.screen_mut().visible[cy + r].imgs.push(frag(r));
            }
        } else {
            let (sem, cmd_id) = (self.current_semantic(), self.cmd_id);
            for r in 0..n_rows {
                if r > 0 { self.linefeed(); }
                let cy = self.screen().cursor_y;
                let row = &mut self.screen_mut().visible[cy];
                row.imgs.push(frag(r));
                // Tag like printed text: the row the shell moved to before OSC 133;C is still
                // marked as prompt, and the image would be drawn inside the block header.
                row.semantic_type = sem;
                row.cmd = cmd_id;
            }
            let last = self.cols.saturating_sub(1);
            self.screen_mut().cursor_x = (col + cols.ceil() as usize).min(last);
            self.pending_wrap = false;
        }
        Ok(())
    }

    fn delete(&mut self, cmd: &Cmd) {
        let free = cmd.d.is_ascii_uppercase();
        let doomed: HashSet<u32> = match cmd.d.to_ascii_lowercase() {
            b'a' => self.screen().visible.iter().flat_map(|r| r.imgs.iter().map(|f| f.slot)).collect(),
            b'i' | b'n' => {
                let id = if cmd.d.eq_ignore_ascii_case(&b'n') { self.gfx.numbers.get(&cmd.n).copied().unwrap_or(0) } else { cmd.i };
                self.gfx.placements.iter().filter(|(_, p)| p.image == id && (cmd.p == 0 || p.id == cmd.p)).map(|e| *e.0).collect()
            }
            b'c' => {
                let g = self.screen();
                let (cx, cy) = (g.cursor_x, g.cursor_y);
                g.visible[cy].imgs.iter().filter(|f| {
                    let w = self.gfx.placements.get(&f.slot).map_or(0, |p| p.cols.ceil() as usize);
                    (f.col as usize..f.col as usize + w).contains(&cx)
                }).map(|f| f.slot).collect()
            }
            b'z' => self.gfx.placements.iter().filter(|(_, p)| p.z == cmd.z).map(|e| *e.0).collect(),
            _ => return,
        };
        let images: HashSet<u32> = doomed.iter().filter_map(|s| self.gfx.placements.get(s).map(|p| p.image)).collect();
        self.gfx.placements.retain(|s, _| !doomed.contains(s));
        self.sweep_rows();
        if free {
            for id in images {
                if !self.gfx.placements.values().any(|p| p.image == id) {
                    self.remove_image(id);
                }
            }
        }
    }

    fn remove_image(&mut self, id: u32) {
        if let Some(img) = self.gfx.images.remove(&id) {
            self.gfx.bytes -= img.rgba.len();
            self.gfx.numbers.retain(|_, v| *v != id);
            self.drop_placements(|p| p.image == id);
        }
    }

    fn drop_placements(&mut self, pred: impl Fn(&Placement) -> bool) {
        let before = self.gfx.placements.len();
        self.gfx.placements.retain(|_, p| !pred(p));
        if self.gfx.placements.len() != before {
            self.sweep_rows();
        }
    }

    /// Forget row fragments whose placement is gone, so blank image rows can collapse again.
    fn sweep_rows(&mut self) {
        let live = &self.gfx.placements;
        for row in self.primary.scrollback.iter_mut().chain(self.primary.visible.iter_mut()).chain(self.alt.visible.iter_mut()) {
            if !row.imgs.is_empty() {
                row.imgs.retain(|f| live.contains_key(&f.slot));
            }
        }
    }
}

/// A failed chunked upload is remembered with this action so its remaining chunks are dropped.
const FAILED: u8 = 0;

fn read_file(path: &[u8], temp: bool, offset: usize, size: usize) -> Result<Vec<u8>, &'static str> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::path::Path::new(std::ffi::OsStr::from_bytes(path));
    let real = std::fs::canonicalize(path).map_err(|_| "ENOENT:no such file")?;
    // The protocol lets any program that can print to the tty make us read a file: refuse
    // device/proc nodes (reads that block or never end) and anything that isn't a plain file.
    if ["/proc", "/sys", "/dev"].iter().any(|p| real.starts_with(p)) && !real.starts_with("/dev/shm") {
        return Err("EBADF:refusing special path");
    }
    let meta = std::fs::metadata(&real).map_err(|_| "ENOENT:no such file")?;
    if !meta.is_file() || meta.len() as usize > QUOTA {
        return Err("EBADF:not a regular file or too large");
    }
    if temp {
        // Only delete what is clearly a protocol temp file, never an arbitrary path we were handed.
        let tmp = std::env::temp_dir();
        let in_tmp = [tmp.as_path(), "/tmp".as_ref(), "/dev/shm".as_ref()].iter().any(|d| real.starts_with(d));
        if !in_tmp || !real.to_string_lossy().contains("tty-graphics-protocol") {
            return Err("EBADF:not a graphics protocol temp file");
        }
    }
    let data = std::fs::read(&real).map_err(|_| "EBADF:cannot read file");
    if temp {
        let _ = std::fs::remove_file(&real);
    }
    let data = data?;
    let start = offset.min(data.len());
    let end = if size == 0 { data.len() } else { start.saturating_add(size).min(data.len()) };
    Ok(data[start..end].to_vec())
}

fn decode(cmd: &Cmd, raw: Vec<u8>) -> Result<(u32, u32, Vec<u8>), &'static str> {
    match cmd.f {
        24 | 32 => {
            let (w, h) = (cmd.s, cmd.v);
            let bpp = (cmd.f / 8) as usize;
            let need = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(bpp)).ok_or("EINVAL:size overflow")?;
            if w == 0 || h == 0 || raw.len() != need || need / bpp * 4 > QUOTA {
                return Err("EINVAL:data size does not match s and v");
            }
            let rgba = if bpp == 4 { raw } else { raw.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect() };
            Ok((w, h, rgba))
        }
        100 => decode_png(&raw).ok_or("EBADPNG:cannot decode PNG"),
        _ => Err("EINVAL:unknown format"),
    }
}

fn decode_png(raw: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    use png::{ColorType, Transformations};
    let mut dec = png::Decoder::new_with_limits(std::io::Cursor::new(raw), png::Limits { bytes: QUOTA });
    // 8-bit output, palette/low-depth expanded and an alpha channel added: only RGBA or GA remain.
    dec.set_transformations(Transformations::EXPAND | Transformations::STRIP_16 | Transformations::ALPHA);
    let mut reader = dec.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    buf.truncate(info.buffer_size());
    let rgba = match info.color_type {
        ColorType::Rgba => buf,
        ColorType::GrayscaleAlpha => buf.as_chunks::<2>().0.iter().flat_map(|&[g, a]| [g, g, g, a]).collect(),
        ColorType::Rgb => buf.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect(),
        ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        ColorType::Indexed => return None,
    };
    Some((info.width, info.height, rgba))
}

/// vte 0.11 drops APC strings, so they are split off here before the bytes reach it.
#[derive(Default)]
pub struct Parser {
    vte: vte::Parser,
    state: Apc,
    buf: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Default)]
enum Apc {
    #[default]
    Ground,
    Esc,
    Body,
    BodyEsc,
}

impl Parser {
    pub fn advance(&mut self, t: &mut Terminal, mut bytes: &[u8]) {
        while let Some((&b, rest)) = bytes.split_first() {
            // Plain output is nearly all of it: hand vte whole runs up to the next ESC.
            if self.state == Apc::Ground {
                let n = bytes.iter().position(|&c| c == 0x1b).unwrap_or(bytes.len());
                for &c in &bytes[..n] {
                    self.vte.advance(t, c);
                }
                if n == bytes.len() {
                    return;
                }
                self.state = Apc::Esc;
                bytes = &bytes[n + 1..];
                continue;
            }
            bytes = rest;
            match self.state {
                Apc::Ground => unreachable!("handled above"),
                Apc::Esc => self.after_esc(t, b),
                Apc::Body if b == 0x1b => self.state = Apc::BodyEsc,
                Apc::Body => {
                    if self.buf.len() <= APC_MAX { self.buf.push(b); }
                }
                Apc::BodyEsc if b == b'\\' => {
                    self.state = Apc::Ground;
                    if self.buf.len() <= APC_MAX && self.buf.first() == Some(&b'G') {
                        t.graphics_command(&self.buf[1..]);
                    }
                    self.buf.clear();
                }
                // ESC not followed by '\' cancels the string and starts a new escape sequence.
                Apc::BodyEsc => {
                    self.buf.clear();
                    self.after_esc(t, b);
                }
            }
        }
    }

    fn after_esc(&mut self, t: &mut Terminal, b: u8) {
        if b == b'_' {
            self.state = Apc::Body;
            self.buf.clear();
            return;
        }
        self.vte.advance(t, 0x1b);
        if b == 0x1b {
            self.state = Apc::Esc;
        } else {
            self.state = Apc::Ground;
            self.vte.advance(t, b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(t: &mut Terminal, s: &str) {
        Parser::default().advance(t, s.as_bytes());
    }

    #[test]
    fn transmit_put_delete() {
        let mut t = Terminal::new(10, 4, [255; 3], [0; 3]);
        t.cell_px = (2.0, 4.0);
        // Query: 1x1 RGB, replies OK, stores nothing.
        feed(&mut t, "\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\");
        assert_eq!(t.responses, b"\x1b_Gi=31;OK\x1b\\");
        assert!(t.gfx.images.is_empty());
        t.responses.clear();

        // 4x8 RGBA in two chunks = 2x2 cells; the cursor ends on the last image row, past its columns.
        let raw = vec![0u8; 4 * 8 * 4];
        let b64 = encode(&raw);
        let (a, b) = b64.split_at(64);
        feed(&mut t, &format!("\x1b_Ga=T,i=7,f=32,s=4,v=8,m=1;{a}\x1b\\text\x1b_Gm=0;{b}\x1b\\"));
        assert_eq!(t.responses, b"\x1b_Gi=7;OK\x1b\\");
        assert_eq!(t.gfx.images[&7].w, 4);
        assert_eq!(t.screen().visible[0].imgs.len(), 1);
        assert_eq!(t.screen().visible[1].imgs[0].row, 1);
        // "text" arrived between chunks and printed normally, so the image starts at column 4.
        assert_eq!(t.get_cell(0, 0).c, 't');
        assert_eq!((t.screen().cursor_x, t.screen().cursor_y), (6, 1));

        // Scrolling carries the fragment along; deleting by id frees rows and data.
        feed(&mut t, "\n\n\n");
        assert!(t.primary.scrollback.iter().any(|r| !r.imgs.is_empty()));
        feed(&mut t, "\x1b_Ga=d,d=I,i=7\x1b\\");
        assert!(t.gfx.images.is_empty() && t.gfx.placements.is_empty());
        assert!(t.primary.scrollback.iter().chain(t.primary.visible.iter()).all(|r| r.imgs.is_empty()));

        // Bad PNG reports an error; quiet=2 suppresses it.
        feed(&mut t, "\x1b_Ga=t,i=3,f=100;AAAA\x1b\\");
        assert!(t.responses.ends_with(b"EBADPNG:cannot decode PNG\x1b\\"));
        t.responses.clear();
        feed(&mut t, "\x1b_Ga=t,i=3,f=100,q=2;AAAA\x1b\\");
        assert!(t.responses.is_empty());
    }

    #[test]
    fn png_and_non_graphics_apc() {
        let mut t = Terminal::new(10, 4, [255; 3], [0; 3]);
        t.cell_px = (1.0, 1.0);
        // 1x1 red PNG.
        let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";
        feed(&mut t, &format!("\x1b_Ga=t,i=1,f=100;{png}\x1b\\"));
        assert_eq!(t.gfx.images[&1].rgba, [255, 0, 0, 255]);
        // Other APCs are swallowed without printing; ESC inside a CSI still reaches vte.
        feed(&mut t, "\x1b_Xjunk\x1b\\ok\x1b[1mB");
        assert_eq!((t.get_cell(0, 0).c, t.get_cell(2, 0).c), ('o', 'B'));
    }

    #[test]
    fn icat_handshake_gets_every_reply() {
        let mut t = Terminal::new(10, 4, [255; 3], [0; 3]);
        // Verbatim from `kitten icat`: it waits for all three replies before the DA1 answer.
        feed(&mut t, "\x1b[?s\x1b[*x\x1b[?8h\x1b_Ga=q,f=24,s=1,v=1,S=3,i=1;MTIz\x1b\\\x1b_Ga=q,f=24,t=t,s=1,v=1,S=46,i=2;L2Rldi9zaG0va2l0dHktdHR5LWdyYXBoaWNzLXByb3RvY29sLTIxMTIxOTQ5Nw\x1b\\\x1b_Ga=q,f=24,t=s,s=1,v=1,S=18,i=3;aWNhdC1XS1VSVzRBWUczM0JV\x1b\\\x1b[c");
        let r = String::from_utf8_lossy(&t.responses).into_owned();
        // i=2 names a /dev/shm file that may or may not exist here; only its reply's presence matters.
        assert!(r.starts_with("\x1b_Gi=1;OK\x1b\\\x1b_Gi=2;"), "{r:?}");
        assert!(r.contains("\x1b_Gi=3;EINVAL") && r.ends_with("\x1b[?62;22c"), "{r:?}");
    }

    fn encode(b: &[u8]) -> String {
        const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut s = String::new();
        for c in b.chunks(3) {
            let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            for i in 0..=c.len() {
                s.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            }
            s.push_str(&"=="[..3 - c.len()]);
        }
        s
    }
}
