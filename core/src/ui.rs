//! How native looks on a terminal: Nord colors, a header, sections, aligned
//! tables, progress bars. Plain text when output isn't a terminal or
//! NO_COLOR is set, so scripts still get something they can read.

use std::fmt::Display;
use std::io::{BufRead, IsTerminal};
use std::sync::OnceLock;

pub type Rgb = (u8, u8, u8);
pub const FROST: Rgb = (0x88, 0xc0, 0xd0);
pub const BLUE: Rgb = (0x81, 0xa1, 0xc1);
pub const TEAL: Rgb = (0x8f, 0xbc, 0xbb);
pub const GREEN: Rgb = (0xa3, 0xbe, 0x8c);
pub const YELLOW: Rgb = (0xeb, 0xcb, 0x8b);
pub const ORANGE: Rgb = (0xd0, 0x87, 0x70);
pub const RED: Rgb = (0xbf, 0x61, 0x6a);
pub const PURPLE: Rgb = (0xb4, 0x8e, 0xad);
pub const DIM: Rgb = (0xa0, 0xaa, 0xbe);
pub const SNOW: Rgb = (0xd8, 0xde, 0xe9);
pub const WHITE: Rgb = (0xec, 0xef, 0xf4);

pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    // CLICOLOR_FORCE: colors in fzf previews and other pipes that render them.
    *ON.get_or_init(|| std::env::var_os("NO_COLOR").is_none() && (std::io::stdout().is_terminal() || std::env::var_os("CLICOLOR_FORCE").is_some_and(|v| v != "0")))
}

pub fn c(rgb: Rgb, s: impl Display) -> String {
    if on() { format!("\x1b[38;2;{};{};{}m{s}\x1b[0m", rgb.0, rgb.1, rgb.2) } else { s.to_string() }
}

pub fn cb(rgb: Rgb, s: impl Display) -> String {
    if on() { format!("\x1b[1;38;2;{};{};{}m{s}\x1b[0m", rgb.0, rgb.1, rgb.2) } else { s.to_string() }
}

pub fn b(s: impl Display) -> String {
    if on() { format!("\x1b[1m{s}\x1b[0m") } else { s.to_string() }
}

pub fn d(s: impl Display) -> String {
    c(DIM, s)
}

/// Visible width: ANSI sequences don't count.
pub fn vis(s: &str) -> usize {
    let mut n = 0;
    let mut esc = false;
    for ch in s.chars() {
        match (esc, ch) {
            (false, '\x1b') => esc = true,
            (true, 'm') => esc = false,
            (true, _) => {}
            _ => n += 1,
        }
    }
    n
}

pub fn pad(s: &str, w: usize) -> String {
    format!("{s}{}", " ".repeat(w.saturating_sub(vis(s))))
}

pub fn width() -> usize {
    cols(libc::STDOUT_FILENO).min(100)
}

fn cols(fd: libc::c_int) -> usize {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: TIOCGWINSZ fills a winsize.
    let ok = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) } == 0;
    if ok && ws.ws_col > 0 { ws.ws_col as usize } else { 80 }
}

/// What `out!` held back since `capture`, when something is collecting it.
static HELD: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub fn emit(args: std::fmt::Arguments) {
    use std::io::Write as _;
    if let Some(held) = HELD.lock().unwrap().as_mut() {
        let _ = std::fmt::Write::write_fmt(held, format_args!("{args}\n"));
        return;
    }
    let _ = writeln!(std::io::stdout(), "{args}");
}

/// Hold back what `out!` prints from here on (warnings still show), for a
/// step whose detail is only worth reading when it fails.
pub fn capture() {
    *HELD.lock().unwrap() = Some(String::new());
}

/// Stop holding back, and hand over what was held.
pub fn captured() -> String {
    HELD.lock().unwrap().take().unwrap_or_default()
}

/// `:: Title` and an optional dim note, the way pacman writes them: a count
/// in parentheses, `Packages (3)`, anything else after a colon.
pub fn section(title: &str, note: &str) {
    let left = format!("{} {}", cb(FROST, "::"), b(title));
    let text = plain(note);
    let text = text.trim();
    if text.is_empty() {
        out!("{left}");
    } else if text.chars().all(|c| c.is_ascii_digit()) {
        out!("{left} ({})", d(note));
    } else {
        out!("{left}{} {}", b(":"), d(note));
    }
}

/// The text without its colors.
pub fn plain(s: &str) -> String {
    let mut out = String::new();
    let mut esc = false;
    for ch in s.chars() {
        match (esc, ch) {
            (false, '\x1b') => esc = true,
            (true, 'm') => esc = false,
            (true, _) => {}
            _ => out.push(ch),
        }
    }
    out
}

pub fn warn(msg: impl Display) {
    use std::io::Write as _;
    crate::log::write("NATIVE", &format!("warning: {}", plain(&msg.to_string())));
    let _ = writeln!(std::io::stdout(), "   {} {msg}", cb(YELLOW, "!"));
}

pub fn ok(msg: impl Display) {
    out!("   {} {msg}", cb(GREEN, "✓"));
}

pub fn human(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} GiB", b / (1024.0 * 1024.0 * 1024.0))
    } else if b >= 1024.0 * 1024.0 {
        format!("{:.1} MiB", b / (1024.0 * 1024.0))
    } else if b >= 1024.0 {
        format!("{:.0} KiB", b / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

pub struct Stats {
    pub packages: usize,
    pub explicit: usize,
    pub orphans: usize,
    /// Sandboxed apps (each has its own packages, not counted above).
    pub apps: usize,
    pub cache: u64,
    /// Packages the plan changes; None before planning.
    pub updates: Option<usize>,
}

const ART: [&str; 4] = [
    "             _    _            ",
    " _ _   __ _ | |_ (_)__ __  ___ ",
    "| ' \\ / _` ||  _|| |\\ V / / -_)",
    "|_||_|\\__,_| \\__||_| \\_/  \\___|",
];

pub fn header(s: &Stats) {
    let kv = |k: &str, v: String| format!("{} {}", d(k), b(v));
    let updates = match s.updates {
        Some(0) => cb(GREEN, "up to date"),
        Some(n) => format!("{} {}", cb(YELLOW, n), d(if n == 1 { "update" } else { "updates" })),
        None => String::new(),
    };
    // Two lines beside the art's lower two.
    let version = format!("{} {}", cb(FROST, "native"), d(env!("CARGO_PKG_VERSION")));
    let right = [
        String::new(),
        String::new(),
        if updates.is_empty() { version } else { format!("{version}  {updates}") },
        format!("{}  {}  {}  {}  {}", kv("packages", s.packages.to_string()), kv("explicit", s.explicit.to_string()), kv("sandboxed", s.apps.to_string()), kv("orphans", s.orphans.to_string()), kv("cache", human(s.cache))),
    ];
    for (art, r) in ART.iter().zip(right) {
        out!("{} {r}", c(WHITE, art));
    }
    out!("");
}

/// One step of a transaction: `(3/7) upgrading name version`.
pub fn step(i: usize, n: usize, verb: &str, name: &str, version: &str) {
    let w = n.to_string().len();
    let color = match verb {
        "removing" => RED,
        "downgrading" => ORANGE,
        "reinstalling" => TEAL,
        "installing" => GREEN,
        _ => FROST,
    };
    out!("   {} {} {} {}", d(format!("({i:>w$}/{n})")), c(color, format!("{verb:<12}")), b(name), d(version));
}

/// Run a script or hook with its output shown under the current step,
/// behind a gutter. True if it succeeded. Output stops being waited for
/// shortly after the process exits, so a daemon it leaves behind holding
/// the pipe can't hang the transaction.
pub fn run_indented(mut cmd: std::process::Command, indent: usize, input: Option<String>) -> std::io::Result<bool> {
    let (reader, writer) = std::io::pipe()?;
    cmd.stdout(writer.try_clone()?).stderr(writer);
    if input.is_some() {
        cmd.stdin(std::process::Stdio::piped());
    }
    let mut child = cmd.spawn()?;
    drop(cmd);
    if let (Some(text), Some(mut stdin)) = (input, child.stdin.take()) {
        use std::io::Write;
        let _ = stdin.write_all(text.as_bytes());
    }
    let gutter = format!("{}{} ", " ".repeat(indent), d("│"));
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(reader).lines() {
            let Ok(line) = line else { break };
            let line = line.rsplit('\r').next().unwrap_or("").trim_end().to_string();
            if !line.is_empty() {
                crate::log::write("OUTPUT", &line);
                out!("{gutter}{line}");
            }
        }
        let _ = tx.send(());
    });
    let status = child.wait()?;
    let _ = rx.recv_timeout(std::time::Duration::from_secs(2));
    Ok(status.success())
}

/// A progress line on stderr, redrawn in place.
pub struct Bar {
    pub label: &'static str,
    started: std::time::Instant,
    tty: bool,
}

impl Bar {
    pub fn new(label: &'static str) -> Bar {
        Bar { label, started: std::time::Instant::now(), tty: std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none() }
    }

    fn line(&self, done: usize, total: usize, bytes: u64, total_bytes: u64) -> String {
        let secs = self.started.elapsed().as_secs_f64().max(0.001);
        let frac = if total_bytes > 0 { bytes as f64 / total_bytes as f64 } else if total > 0 { done as f64 / total as f64 } else { 1.0 };
        let cells = 24;
        let full = ((frac.clamp(0.0, 1.0)) * cells as f64).round() as usize;
        let bar = format!("{}{}", cb(FROST, "━".repeat(full)), d("━".repeat(cells - full)));
        let head = format!("{} {:<12} ", cb(FROST, "::"), b(self.label));
        let mut parts = vec![bar, b(format!("{done}/{total}")), d(format!("{} / {}", human(bytes), human(total_bytes))), d(format!("{}/s", human((bytes as f64 / secs) as u64)))];
        // A line that wraps can't be redrawn in place: drop what matters least until it fits.
        let room = cols(libc::STDERR_FILENO).saturating_sub(1);
        for drop in [3, 2, 0] {
            if vis(&head) + vis(&parts.join("  ")) <= room {
                break;
            }
            parts.remove(drop);
        }
        let line = format!("{head}{}", parts.join("  "));
        if vis(&line) <= room { line } else { plain(&line).chars().take(room).collect() }
    }

    pub fn draw(&self, done: usize, total: usize, bytes: u64, total_bytes: u64) {
        if self.tty {
            err_inline(&format!("\r{}\x1b[K", self.line(done, total, bytes, total_bytes)));
        }
    }

    pub fn finish(&self, total: usize, total_bytes: u64) {
        let took = self.started.elapsed().as_secs_f64();
        if self.tty {
            err_inline("\r\x1b[2K");
        }
        section(&format!("{} {total} {}", self.label, if total == 1 { "package" } else { "packages" }), &format!("{} in {took:.1}s", human(total_bytes)));
    }
}

fn err_inline(s: &str) {
    use std::io::Write;
    let mut e = std::io::stderr();
    let _ = e.write_all(s.as_bytes());
    let _ = e.flush();
}

/// When, for people: "today 01:50", "yesterday 23:10", "Nov 26 14:02".
pub fn when(unix: i64) -> String {
    let fmt = |t: i64, f: &std::ffi::CStr| -> (String, i32) {
        // SAFETY: localtime_r and strftime with valid pointers and a sized buffer.
        unsafe {
            let t = t as libc::time_t;
            let mut tm: libc::tm = std::mem::zeroed();
            libc::localtime_r(&t, &mut tm);
            let mut buf = [0u8; 64];
            let n = libc::strftime(buf.as_mut_ptr() as *mut libc::c_char, buf.len(), f.as_ptr(), &tm);
            (String::from_utf8_lossy(&buf[..n]).to_string(), tm.tm_yday + tm.tm_year * 366)
        }
    };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (_, today) = fmt(now, c"%H:%M");
    let (hm, day) = fmt(unix, c"%H:%M");
    match today - day {
        0 => format!("today {hm}"),
        1 => format!("yesterday {hm}"),
        _ => fmt(unix, c"%b %d %H:%M").0,
    }
}
