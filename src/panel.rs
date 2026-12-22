//! Side panel (fastfetch replacement): distro logo, system info and looping gifs/videos.
//! Everything slow runs on threads that live only while the panel is on screen.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader};
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Weak};
use std::thread;
use std::time::{Duration, Instant};
use winit::event_loop::EventLoopProxy;

use crate::app::AppEvent;
use crate::config::theme::PanelConfig;

/// (id stored in kterm.toml, label). Rows are drawn in the order the config lists them.
pub const FIELDS: [(&str, &str); 15] = [
    ("host", "Equipo"),
    ("kernel", "Kernel"),
    ("uptime", "Activo"),
    ("packages", "Paquetes"),
    ("shell", "Shell"),
    ("wm", "Escritorio"),
    ("cpu", "CPU"),
    ("gpu", "GPU"),
    ("cpu_use", "Uso CPU"),
    ("temp", "Temp. CPU"),
    ("memory", "Memoria"),
    ("disk", "Disco /"),
    ("lan", "Red local"),
    ("net_down", "Bajada"),
    ("net_up", "Subida"),
];

/// Media is decoded to fit this square, which bounds memory and per-frame upload cost.
const MAX_PX: u32 = 480;
const FRAME: Duration = Duration::from_millis(40);
/// Clips whose decoded frames fit here loop from RAM; longer ones are decoded again every loop.
const CACHE_MAX: usize = 64 << 20;
const REFRESH: Duration = Duration::from_secs(1);
/// Samples kept per live value: one minute of graph.
pub const HISTORY: usize = 60;

/// Latest text of each field and the recent samples of the live ones (percentages, or bytes/s for net_*).
#[derive(Default)]
pub struct Info {
    text: HashMap<&'static str, String>,
    history: HashMap<&'static str, VecDeque<f32>>,
}

/// One refresh from the info thread: (field, text, sample).
pub type Update = Vec<(&'static str, String, Option<f32>)>;

impl Info {
    pub fn update(&mut self, items: Update) {
        for (id, text, sample) in items {
            self.text.insert(id, text);
            if let Some(v) = sample {
                let h = self.history.entry(id).or_default();
                h.push_back(v);
                if h.len() > HISTORY {
                    h.pop_front();
                }
            }
        }
    }
}

pub struct Row {
    pub label: &'static str,
    pub value: String,
    /// Recent samples scaled to 0..=1, newest last; empty for fields that are only text.
    pub samples: Vec<f32>,
    /// Close to its limit: drawn in the error color.
    pub alert: bool,
}

#[derive(Debug, PartialEq)]
pub struct Frame {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

/// What the engine draws, besides the media.
pub struct PanelView {
    pub logo: char,
    pub title: String,
    pub os: String,
    pub rows: Vec<Row>,
}

pub fn view(cfg: &PanelConfig, info: &Info) -> PanelView {
    let get = |id: &str| info.text.get(id).cloned().unwrap_or_default();
    PanelView {
        logo: logo(&get("distro")),
        title: get("user"),
        os: get("os"),
        rows: cfg.fields.iter()
            .filter_map(|f| FIELDS.iter().find(|(id, _)| id == f))
            .map(|(id, label)| {
                let raw = info.history.get(id);
                let rate = id.starts_with("net_");
                // Rates have no maximum: scale to the busiest second shown, with a floor so idle chatter stays low.
                let max = if rate { raw.into_iter().flatten().fold(10_240.0, |a: f32, &b| a.max(b)) } else { 100.0 };
                let samples: Vec<f32> = raw.into_iter().flatten().map(|v| (v / max).clamp(0.0, 1.0)).collect();
                let alert = !rate && samples.last().is_some_and(|&v| v >= 0.9);
                Row { label, value: info.text.get(id).cloned().unwrap_or_else(|| "…".into()), samples, alert }
            })
            .collect(),
    }
}

/// Font Logos glyph (bundled Nerd Font) for the first known id in "ID ID_LIKE...".
fn logo(ids: &str) -> char {
    ids.split_whitespace().find_map(|id| Some(match id {
        "almalinux" => '\u{f31d}',
        "alpine" => '\u{f300}',
        "arch" | "archarm" => '\u{f303}',
        "artix" => '\u{f31f}',
        "centos" => '\u{f304}',
        "debian" => '\u{f306}',
        "deepin" => '\u{f321}',
        "devuan" => '\u{f307}',
        "elementary" => '\u{f309}',
        "endeavouros" => '\u{f322}',
        "fedora" => '\u{f30a}',
        "garuda" => '\u{f337}',
        "gentoo" => '\u{f30d}',
        "guix" => '\u{f325}',
        "kali" => '\u{f327}',
        "linuxmint" => '\u{f30e}',
        "mageia" => '\u{f310}',
        "manjaro" => '\u{f312}',
        "mx" => '\u{f33f}',
        "neon" => '\u{f331}',
        "nixos" => '\u{f313}',
        "nobara" => '\u{f380}',
        "opensuse" | "opensuse-leap" | "opensuse-tumbleweed" | "suse" => '\u{f314}',
        "parrot" => '\u{f329}',
        "pop" => '\u{f32a}',
        "postmarketos" => '\u{f374}',
        "raspbian" => '\u{f315}',
        "rhel" => '\u{f316}',
        "rocky" => '\u{f32b}',
        "slackware" => '\u{f318}',
        "solus" => '\u{f32d}',
        "ubuntu" => '\u{f31b}',
        "void" => '\u{f32e}',
        "zorin" => '\u{f32f}',
        _ => return None,
    })).unwrap_or('\u{f31a}')
}

/// Path typed, pasted or written in the config; `~/` and pasted `file://` are accepted.
pub fn media_path(s: &str) -> PathBuf {
    let s = s.trim();
    let s = s.strip_prefix("file://").unwrap_or(s);
    match (s.strip_prefix("~/"), dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(s),
    }
}

/// Starts the info and player threads; they stop soon after the returned handle is dropped.
pub fn start(media: &[String], proxy: &EventLoopProxy<AppEvent>) -> Arc<()> {
    let run = Arc::new(());
    let (alive, tx) = (Arc::downgrade(&run), proxy.clone());
    thread::spawn(move || {
        let mut live = Live::new();
        let mut info = static_info();
        loop {
            info.extend(live.sample());
            if alive.strong_count() == 0 || tx.send_event(AppEvent::PanelInfo(std::mem::take(&mut info))).is_err() {
                break;
            }
            thread::sleep(REFRESH);
        }
    });
    for (slot, path) in media.iter().enumerate() {
        let (path, alive, tx) = (media_path(path), Arc::downgrade(&run), proxy.clone());
        thread::spawn(move || play(&path, slot, &alive, &tx));
    }
    run
}

fn play(path: &Path, slot: usize, run: &Weak<()>, proxy: &EventLoopProxy<AppEvent>) {
    let mut next = Instant::now();
    let mut last: Option<Arc<Frame>> = None;
    // Paces playback; ffmpeg just blocks on the full pipe meanwhile. False = stop playing.
    let mut show = |f: &Arc<Frame>| {
        thread::sleep(next.saturating_duration_since(Instant::now()));
        next = (next + FRAME).max(Instant::now());
        if run.strong_count() == 0 {
            return false;
        }
        // A 10 fps gif repeats frames at our rate: don't repaint the window for those.
        if last.as_ref().is_some_and(|l| Arc::ptr_eq(l, f)) {
            return true;
        }
        last = Some(f.clone());
        proxy.send_event(AppEvent::PanelFrame(run.clone(), slot, f.clone())).is_ok()
    };
    let mut cache = Some(Vec::new());
    loop {
        // "file:" keeps odd names from being read as options or network protocols.
        let mut input = std::ffi::OsString::from("file:");
        input.push(path);
        let spawned = Command::new("ffmpeg").args(["-nostdin", "-v", "error", "-i"]).arg(input)
            .args(["-map", "0:v:0", "-vf"])
            .arg(format!("fps=25,scale=w='min({MAX_PX},iw)':h='min({MAX_PX},ih)':force_original_aspect_ratio=decrease"))
            .args(["-f", "image2pipe", "-c:v", "pam", "-pix_fmt", "rgba", "-"])
            .stdin(Stdio::null()).stdout(Stdio::piped()).spawn();
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => return eprintln!("kterm: ffmpeg: {e}"),
        };
        let mut out = BufReader::new(child.stdout.take().expect("stdout is piped"));
        let (mut frames, mut bytes, mut playing) = (0, 0, true);
        let mut prev: Option<Arc<Frame>> = None;
        while let Some(f) = read_pam(&mut out).filter(|_| playing) {
            let f = match &prev {
                Some(p) if **p == f => p.clone(),
                _ => {
                    bytes += f.rgba.len();
                    Arc::new(f)
                }
            };
            prev = Some(f.clone());
            if bytes > CACHE_MAX {
                cache = None;
            }
            if let Some(c) = &mut cache {
                c.push(f.clone());
            }
            frames += 1;
            playing = show(&f);
        }
        let _ = child.kill();
        let _ = child.wait();
        // One frame is a still picture (already on screen); none is an unreadable file.
        if !playing || frames <= 1 {
            return;
        }
        if let Some(c) = &cache {
            while c.iter().all(&mut show) {}
            return;
        }
    }
}

/// Next frame of ffmpeg's PAM stream: a text header, then w*h RGBA pixels.
fn read_pam(r: &mut impl BufRead) -> Option<Frame> {
    let (mut w, mut h) = (0, 0);
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).ok()? == 0 {
            return None;
        }
        match line.trim_end().split_once(' ') {
            Some(("WIDTH", v)) => w = v.parse().ok()?,
            Some(("HEIGHT", v)) => h = v.parse().ok()?,
            None if line == "ENDHDR\n" => break,
            _ => {}
        }
    }
    if !(1..=MAX_PX).contains(&w) || !(1..=MAX_PX).contains(&h) {
        return None;
    }
    let mut rgba = vec![0; (w * h * 4) as usize];
    r.read_exact(&mut rgba).ok()?;
    Some(Frame { w, h, rgba })
}

fn read(path: &str) -> Option<String> {
    let s = fs::read_to_string(path).ok()?.trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn run_cmd(program: &str, args: &[&str]) -> Option<String> {
    // C locale: the parsers below match English field names.
    let out = Command::new(program).args(args).env("LC_ALL", "C").stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn collect(items: Vec<(&'static str, Option<String>)>) -> Update {
    items.into_iter().map(|(k, v)| (k, v.unwrap_or_else(|| "?".into()), None)).collect()
}

fn static_info() -> Update {
    let release = read("/etc/os-release").or_else(|| read("/usr/lib/os-release")).unwrap_or_default();
    let os = |key: &str| release.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).map(|v| v.trim_matches(['"', '\'']).to_string());
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let dmi = |f: &str| read(&format!("/sys/devices/virtual/dmi/id/{f}"));
    // Lenovo puts a part number in product_name and the real model in product_version.
    let model = if dmi("sys_vendor").as_deref() == Some("LENOVO") { dmi("product_version") } else { dmi("product_name") };
    let cpu = read("/proc/cpuinfo").and_then(|s| s.lines().find(|l| l.starts_with("model name")).and_then(|l| Some(l.split_once(':')?.1.trim().to_string())));
    collect(vec![
        ("distro", Some(format!("{} {}", os("ID").unwrap_or_default(), os("ID_LIKE").unwrap_or_default()))),
        ("os", os("PRETTY_NAME")),
        ("user", Some(format!("{}@{}", env("USER").unwrap_or_default(), read("/proc/sys/kernel/hostname").unwrap_or_default()))),
        ("host", model),
        ("kernel", read("/proc/sys/kernel/osrelease")),
        ("packages", packages().map(|n| n.to_string())),
        ("shell", env("SHELL").map(|s| s.rsplit('/').next().unwrap_or_default().to_string())),
        ("wm", env("XDG_CURRENT_DESKTOP").or_else(|| env("DESKTOP_SESSION"))),
        ("cpu", cpu.map(|c| c.replace("(R)", "").replace("(TM)", "").replace(" CPU", ""))),
        ("gpu", run_cmd("lspci", &["-mm"]).and_then(|s| gpus(&s))),
    ])
}

fn packages() -> Option<usize> {
    if let Ok(dir) = fs::read_dir("/var/lib/pacman/local") {
        return Some(dir.flatten().filter(|e| e.path().is_dir()).count());
    }
    if let Some(s) = read("/var/lib/dpkg/status") {
        return Some(s.lines().filter(|l| *l == "Status: install ok installed").count());
    }
    run_cmd("xbps-query", &["-l"]).or_else(|| run_cmd("rpm", &["-qa"])).map(|s| s.lines().count())
}

/// `lspci -mm`: slot "class" "vendor" "device" ...; the marketing name is in the device's brackets.
fn gpus(lspci: &str) -> Option<String> {
    let names: Vec<&str> = lspci.lines().filter_map(|l| {
        let f: Vec<&str> = l.split('"').collect();
        let (class, dev) = (*f.get(1)?, *f.get(5)?);
        let name = dev.rsplit_once('[').and_then(|(_, n)| n.strip_suffix(']')).unwrap_or(dev);
        ["VGA", "3D", "Display"].iter().any(|c| class.starts_with(c)).then_some(name)
    }).collect();
    (!names.is_empty()).then(|| names.join(" + "))
}

/// Counters from the previous sample: CPU use and network rates are differences.
struct Live {
    cpu: Option<(u64, u64)>,
    net: (u64, u64),
    at: Instant,
    ticks: u32,
    disk: Option<(u64, u64)>,
    temp: Option<PathBuf>,
}

impl Live {
    fn new() -> Self {
        Live { cpu: cpu_times(&read("/proc/stat").unwrap_or_default()), net: net_bytes(), at: Instant::now(), ticks: 0, disk: None, temp: temp_sensor() }
    }

    fn sample(&mut self) -> Update {
        let uptime = read("/proc/uptime").and_then(|s| s.split('.').next()?.parse::<u64>().ok()).map(|s| {
            let (d, h, m, s) = (s / 86400, s / 3600 % 24, s / 60 % 60, s % 60);
            if d > 0 { format!("{d}d {h}h {m}m {s:02}s") } else { format!("{h}h {m}m {s:02}s") }
        });
        // Connecting a UDP socket sends nothing; it only makes the kernel pick the outgoing address.
        let lan = UdpSocket::bind("0.0.0.0:0").and_then(|s| s.connect("192.0.2.1:9").and_then(|_| s.local_addr())).ok().map(|a| a.ip().to_string());
        let mut out = collect(vec![("uptime", uptime), ("lan", lan)]);

        let meminfo = read("/proc/meminfo").unwrap_or_default();
        let mem = |key: &str| meminfo.lines().find_map(|l| l.strip_prefix(key)?.split_whitespace().next()?.parse::<u64>().ok());
        let memory = mem("MemTotal:").zip(mem("MemAvailable:")).map(|(total, free)| (total.saturating_sub(free), total));
        // std has no statvfs and df is a process: disks fill slowly, so ask only now and then.
        if self.ticks.is_multiple_of(10) {
            self.disk = run_cmd("df", &["-Pk", "/"]).and_then(|s| {
                let mut f = s.lines().nth(1)?.split_whitespace().skip(1).map(|v| v.parse::<u64>().ok());
                let total = f.next()??;
                Some((f.next()??, total))
            });
        }
        self.ticks = self.ticks.wrapping_add(1);
        for (id, v) in [("memory", memory), ("disk", self.disk)] {
            let text = v.map_or("?".into(), |(used, total)| usage(used, total));
            out.push((id, text, v.map(|(used, total)| used as f32 * 100.0 / total.max(1) as f32)));
        }

        let cpu = cpu_times(&read("/proc/stat").unwrap_or_default());
        if let (Some((busy, total)), Some((busy0, total0))) = (cpu, self.cpu)
            && total > total0
        {
            let pct = busy.saturating_sub(busy0) as f32 * 100.0 / (total - total0) as f32;
            out.push(("cpu_use", format!("{pct:.0}%"), Some(pct)));
        }
        self.cpu = cpu;

        let temp = self.temp.as_ref().and_then(|p| read(p.to_str()?)?.parse::<f32>().ok()).map(|v| v / 1000.0);
        out.push(("temp", temp.map_or("?".into(), |t| format!("{t:.0} °C")), temp));

        let (net, now) = (net_bytes(), Instant::now());
        let secs = (now - self.at).as_secs_f32().max(0.001);
        for (id, new, old) in [("net_down", net.0, self.net.0), ("net_up", net.1, self.net.1)] {
            // An interface going away makes the total drop.
            let rate = new.saturating_sub(old) as f32 / secs;
            let text = if rate >= 1048576.0 { format!("{:.1} MiB/s", rate / 1048576.0) } else { format!("{:.0} KiB/s", rate / 1024.0) };
            out.push((id, text, Some(rate)));
        }
        (self.net, self.at) = (net, now);
        out
    }
}

/// (busy, total) jiffies from /proc/stat's first line: user nice system idle iowait irq softirq steal.
fn cpu_times(stat: &str) -> Option<(u64, u64)> {
    let f: Vec<u64> = stat.lines().next()?.strip_prefix("cpu ")?.split_whitespace().take(8).map_while(|v| v.parse().ok()).collect();
    let total: u64 = f.iter().sum();
    Some((total - f.get(3)? - f.get(4)?, total))
}

/// Total bytes (received, sent) of real interfaces; bridges, VPNs and containers would count twice.
fn net_bytes() -> (u64, u64) {
    let count = |p: &Path, f: &str| fs::read_to_string(p.join("statistics").join(f)).ok().and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(0);
    fs::read_dir("/sys/class/net").into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.join("device").exists())
        .fold((0, 0), |(rx, tx), p| (rx + count(&p, "rx_bytes"), tx + count(&p, "tx_bytes")))
}

/// Whole-package sensor of Intel, AMD and most ARM boards.
fn temp_sensor() -> Option<PathBuf> {
    fs::read_dir("/sys/class/hwmon").ok()?.flatten().map(|e| e.path())
        .find(|p| fs::read_to_string(p.join("name")).is_ok_and(|n| ["coretemp", "k10temp", "zenpower", "cpu_thermal"].contains(&n.trim())))
        .map(|p| p.join("temp1_input"))
}

fn usage(used_kb: u64, total_kb: u64) -> String {
    let gib = |kb: u64| kb as f64 / 1048576.0;
    format!("{:.1} / {:.1} GiB ({}%)", gib(used_kb), gib(total_kb), used_kb * 100 / total_kb.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pam_stream_splits_into_frames() {
        let one = b"P7\nWIDTH 1\nHEIGHT 2\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n\n\n234567";
        let mut stream = &[&one[..], &one[..], b"P7\nWIDTH 9"].concat()[..];
        for _ in 0..2 {
            assert_eq!(read_pam(&mut stream), Some(Frame { w: 1, h: 2, rgba: b"\n\n234567".to_vec() }));
        }
        assert_eq!(read_pam(&mut stream), None);
        assert_eq!(read_pam(&mut &b"WIDTH 99999\nHEIGHT 2\nENDHDR\n"[..]), None);
    }

    #[test]
    fn logo_and_gpu_names() {
        assert_eq!(logo("void "), '\u{f32e}');
        assert_eq!(logo("derivada ubuntu debian"), '\u{f31b}');
        assert_eq!(logo(""), '\u{f31a}');
        let s = "00:02.0 \"VGA compatible controller\" \"Intel\" \"Kaby Lake [HD 630]\" -r04\n00:1f.0 \"ISA bridge\" \"Intel\" \"x\"\n02:00.0 \"3D controller\" \"NVIDIA\" \"GM108M\" -ra2";
        assert_eq!(gpus(s).as_deref(), Some("HD 630 + GM108M"));
    }

    #[test]
    fn live_values_keep_scaled_history() {
        assert_eq!(cpu_times("cpu  10 0 10 70 10 0 0 0 5 0\ncpu0 1"), Some((20, 100)));
        let mut info = Info::default();
        for i in 0..HISTORY + 5 {
            info.update(vec![("cpu_use", "95%".into(), Some(95.0)), ("net_up", String::new(), Some(i as f32 * 1e6)), ("kernel", "6".into(), None)]);
        }
        let cfg = PanelConfig { fields: ["net_up", "cpu_use", "kernel", "nope"].map(String::from).to_vec(), ..Default::default() };
        let rows = view(&cfg, &info).rows;
        assert_eq!(rows.iter().map(|r| r.samples.len()).collect::<Vec<_>>(), [HISTORY, HISTORY, 0]);
        assert!(rows[0].samples.last() == Some(&1.0) && !rows[0].alert && rows[1].alert);
    }
}
