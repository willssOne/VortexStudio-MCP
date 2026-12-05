//! Driving the running Studio. Linux only: Studio under Wine, windows found and
//! captured through Hyprland (`hyprctl`, `grim`), input sent by a small helper
//! (`helper/vsctl.c`) running in Studio's own Wine prefix.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::thread::sleep;
use std::time::{Duration, Instant};

use serde_json::Value;

type Result<T> = std::result::Result<T, String>;

const HELPER_SOURCE: &str = include_str!("../helper/vsctl.c");

/// Places in Studio 0.11's interface, in interface points from the top left.
mod ui {
    pub const HOME_TAB: (f64, f64) = (21.0, 9.0);
    pub const TEST_TAB: (f64, f64) = (84.0, 9.0);
    pub const PLAY: (f64, f64) = (20.0, 32.0);
    pub const STOP: (f64, f64) = (52.0, 32.0);
    pub const EXPORT_COPY: (f64, f64) = (454.0, 33.0);
    pub const IMPORT_PROJECT: (f64, f64) = (523.0, 36.0);
    pub const WELCOME_TAB: (f64, f64) = (18.0, 75.0);
    pub const IMPORT_FILE_LINK: (f64, f64) = (50.0, 151.0);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Editor,
    Playtest,
    Dialog,
}

impl Kind {
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "editor" | "studio" => Ok(Self::Editor),
            "playtest" => Ok(Self::Playtest),
            "dialog" => Ok(Self::Dialog),
            _ => Err(format!(
                "window is \"editor\", \"playtest\" or \"dialog\", not {s:?}"
            )),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Editor => "editor",
            Self::Playtest => "playtest",
            Self::Dialog => "dialog",
        }
    }

    fn helper_name(self) -> Result<&'static str> {
        match self {
            Self::Editor => Ok("studio"),
            Self::Playtest => Ok("playtest"),
            Self::Dialog => Err("input can't be sent to a file dialog".into()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Window {
    pub kind: Kind,
    pub title: String,
    /// Hyprland's capture id, for `grim -T`.
    pub id: String,
    pub pid: u64,
    /// Logical (compositor) width.
    pub width: f64,
}

fn parse_windows(clients: &Value) -> Vec<Window> {
    let list = clients.as_array().map(Vec::as_slice).unwrap_or_default();
    list.iter()
        .filter(|c| {
            c["class"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("vortexstudio.exe"))
        })
        .filter_map(|c| {
            let title = c["title"].as_str()?.to_string();
            let kind = if title.starts_with("Playtest") {
                Kind::Playtest
            } else if title.starts_with("Vortex Studio") {
                Kind::Editor
            } else {
                Kind::Dialog
            };
            Some(Window {
                kind,
                title,
                id: c["stableId"].as_str()?.to_string(),
                pid: c["pid"].as_u64()?,
                width: c["size"][0].as_f64()?,
            })
        })
        .collect()
}

pub fn windows() -> Result<Vec<Window>> {
    let out = Command::new("hyprctl")
        .args(["clients", "-j"])
        .output()
        .map_err(|e| format!("live Studio control needs Linux with Hyprland (hyprctl: {e})"))?;
    let json: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("hyprctl didn't answer with JSON: {e}"))?;
    Ok(parse_windows(&json))
}

fn find(kind: Kind) -> Result<Window> {
    windows()?
        .into_iter()
        .find(|w| w.kind == kind)
        .ok_or_else(|| format!("no Studio {} window is open", kind.name()))
}

/// Only one thing may click around in Studio at a time.
pub fn lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn cache_dir() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .ok_or("neither XDG_CACHE_HOME nor HOME is set")?;
    let dir = base.join("vortexstudio-mcp");
    fs::create_dir_all(&dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
    Ok(dir)
}

fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf29ce484222325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    })
}

/// The compiled input helper, built on first use.
fn helper() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("VORTEX_VSCTL") {
        return Ok(p.into());
    }
    let dir = cache_dir()?;
    let stem = format!("vsctl-{:016x}", fnv(HELPER_SOURCE));
    let exe = dir.join(format!("{stem}.exe"));
    if exe.exists() {
        return Ok(exe);
    }
    let source = dir.join(format!("{stem}.c"));
    fs::write(&source, HELPER_SOURCE).map_err(|e| format!("can't write the helper: {e}"))?;
    let compilers: [&[&str]; 2] = [
        &["x86_64-w64-mingw32-gcc"],
        &["zig", "cc", "-target", "x86_64-windows-gnu"],
    ];
    let mut errors = String::new();
    for c in compilers {
        let built = Command::new(c[0])
            .args(&c[1..])
            .arg("-O2")
            .arg(&source)
            .arg("-o")
            .arg(&exe)
            .args(["-luser32", "-lshell32"])
            .current_dir(&dir)
            .output();
        match built {
            Ok(o) if o.status.success() => return Ok(exe),
            Ok(o) => errors.push_str(&String::from_utf8_lossy(&o.stderr)),
            Err(_) => {}
        }
    }
    Err(format!(
        "can't build the input helper, install zig or mingw-w64-gcc (or point VORTEX_VSCTL at a built vsctl.exe). {errors}"
    ))
}

/// A command that joins the same Wine prefix and display driver as Studio.
fn wine(studio_pid: u64) -> Command {
    let env = fs::read(format!("/proc/{studio_pid}/environ")).unwrap_or_default();
    let var = |name: &str| {
        env.split(|&b| b == 0).find_map(|kv| {
            let kv = std::str::from_utf8(kv).ok()?;
            kv.strip_prefix(name)?.strip_prefix('=').map(str::to_string)
        })
    };
    let mut cmd = Command::new("wine");
    cmd.env("WINEDEBUG", "-all");
    if let Some(prefix) = var("WINEPREFIX") {
        cmd.env("WINEPREFIX", prefix);
    }
    if !env.is_empty() {
        match var("DISPLAY") {
            Some(d) => cmd.env("DISPLAY", d),
            None => cmd.env_remove("DISPLAY"),
        };
    }
    cmd
}

fn run(mut cmd: Command, limit: Duration) -> Result<Output> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("can't start {:?}: {e}", cmd.get_program()))?;
    let start = Instant::now();
    while child.try_wait().map_err(|e| e.to_string())?.is_none() {
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "{:?} took too long and was stopped",
                cmd.get_program()
            ));
        }
        sleep(Duration::from_millis(50));
    }
    child.wait_with_output().map_err(|e| e.to_string())
}

fn vsctl(args: &[&str]) -> Result<String> {
    let pid = windows()?
        .first()
        .map(|w| w.pid)
        .ok_or("Vortex Studio isn't running")?;
    let mut cmd = wine(pid);
    cmd.arg(helper()?).args(args);
    let out = run(cmd, Duration::from_secs(60))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if why.is_empty() {
            format!("the input helper failed ({})", out.status)
        } else {
            why
        })
    }
}

/// Client size in pixels, which is also the size of a full screenshot.
pub fn client_size(kind: Kind) -> Result<(u32, u32)> {
    let list = vsctl(&["list"])?;
    list.lines()
        .find_map(|line| {
            let mut f = line.split('\t');
            let title = f.next()?;
            if title.starts_with("Playtest") != (kind == Kind::Playtest) {
                return None;
            }
            Some((
                f.next()?.trim().parse().ok()?,
                f.next()?.trim().parse().ok()?,
            ))
        })
        .ok_or_else(|| format!("no Studio {} window is open", kind.name()))
}

pub struct Shot {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub client_width: u32,
}

pub fn screenshot(kind: Kind, max_width: u32) -> Result<Shot> {
    let window = find(kind)?;
    let client_width = match kind {
        Kind::Dialog => (window.width * 2.0) as u32,
        _ => client_size(kind)?.0,
    };
    let factor = (f64::from(max_width.clamp(200, 4000)) / f64::from(client_width)).min(1.0);
    // to a file, so the time limit holds while the picture is bigger than a pipe
    let file = cache_dir()?.join(format!("shot-{}.jpg", std::process::id()));
    let mut cmd = Command::new("grim");
    cmd.args([
        "-t",
        "jpeg",
        "-q",
        "85",
        "-s",
        &format!("{factor:.6}"),
        "-T",
        &window.id,
    ])
    .arg(&file);
    // grim waits for the window's next frame, which a hidden window may never draw
    let out = run(cmd, Duration::from_secs(8)).map_err(|e| {
        format!(
            "couldn't capture the {} window ({e}). It most likely isn't being drawn because it is on a hidden workspace: ask the user to bring it into view.",
            kind.name()
        )
    })?;
    if !out.status.success() {
        return Err(format!(
            "screenshots need grim: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let data = fs::read(&file).map_err(|e| format!("can't read the screenshot: {e}"))?;
    let _ = fs::remove_file(&file);
    let width = jpeg_width(&data).ok_or("grim didn't return a JPEG")?;
    Ok(Shot {
        jpeg: data,
        width,
        client_width,
    })
}

fn jpeg_width(data: &[u8]) -> Option<u32> {
    let mut at = 2;
    while at + 9 < data.len() {
        if data[at] != 0xff {
            return None;
        }
        let marker = data[at + 1];
        if (0xc0..=0xc3).contains(&marker) {
            return Some(u32::from(u16::from_be_bytes([data[at + 7], data[at + 8]])));
        }
        at += 2 + usize::from(u16::from_be_bytes([data[at + 2], data[at + 3]]));
    }
    None
}

/// Turns a point read off a screenshot `shot_width` wide into client pixels.
fn to_client(kind: Kind, point: (f64, f64), shot_width: Option<u32>) -> Result<(String, String)> {
    let scale = match shot_width {
        Some(w) if w > 0 => f64::from(client_size(kind)?.0) / f64::from(w),
        _ => 1.0,
    };
    Ok((
        format!("{}", (point.0 * scale).round() as i64),
        format!("{}", (point.1 * scale).round() as i64),
    ))
}

pub fn click(kind: Kind, point: (f64, f64), shot_width: Option<u32>, button: &str) -> Result<()> {
    let (x, y) = to_client(kind, point, shot_width)?;
    vsctl(&["click", kind.helper_name()?, &x, &y, button])?;
    Ok(())
}

pub fn drag(
    kind: Kind,
    from: (f64, f64),
    to: (f64, f64),
    shot_width: Option<u32>,
    button: &str,
) -> Result<()> {
    let (x1, y1) = to_client(kind, from, shot_width)?;
    let (x2, y2) = to_client(kind, to, shot_width)?;
    vsctl(&["drag", kind.helper_name()?, &x1, &y1, &x2, &y2, button])?;
    Ok(())
}

pub fn look(kind: Kind, dx: i32, dy: i32) -> Result<()> {
    vsctl(&[
        "look",
        kind.helper_name()?,
        &dx.to_string(),
        &dy.to_string(),
    ])?;
    Ok(())
}

pub fn scroll(kind: Kind, point: (f64, f64), shot_width: Option<u32>, notches: i32) -> Result<()> {
    let (x, y) = to_client(kind, point, shot_width)?;
    vsctl(&["scroll", kind.helper_name()?, &x, &y, &notches.to_string()])?;
    Ok(())
}

pub fn key(kind: Kind, keys: &str, held_ms: u32) -> Result<()> {
    vsctl(&["key", kind.helper_name()?, keys, &held_ms.to_string()])?;
    Ok(())
}

pub fn type_text(kind: Kind, text: &str) -> Result<()> {
    vsctl(&["text", kind.helper_name()?, text])?;
    Ok(())
}

/// Height in rows of the blue highlight behind the selected toolbar tab, from a
/// binary PPM (P6) picture of the editor.
fn tab_highlight_rows(ppm: &[u8]) -> Option<usize> {
    let mut fields = Vec::new();
    let mut at = 0;
    while fields.len() < 4 {
        while ppm.get(at)?.is_ascii_whitespace() {
            at += 1;
        }
        let start = at;
        while !ppm.get(at)?.is_ascii_whitespace() {
            at += 1;
        }
        fields.push(std::str::from_utf8(&ppm[start..at]).ok()?);
    }
    let (w, h): (usize, usize) = (fields[1].parse().ok()?, fields[2].parse().ok()?);
    let pixels = &ppm[at + 1..];
    // the tabs sit in the top left, Publish (also blue) is at the far right
    let blue = |y: usize| {
        (0..w * 2 / 3)
            .filter(|x| {
                pixels.get((y * w + x) * 3..(y * w + x) * 3 + 3).is_some_and(|p| {
                    // also matches the dimmed shade Studio uses on the Welcome tab
                    let [r, g, b] = [p[0], p[1], p[2]].map(u32::from);
                    b > 130 && b > r * 3 && b * 10 > g * 17
                })
            })
            .count()
            > 20
    };
    let rows = (0..h.min(100)).skip_while(|&y| !blue(y)).take_while(|&y| blue(y)).count();
    (rows >= 8).then_some(rows)
}

/// Window pixels per interface point. Studio can be zoomed with Ctrl and +/-,
/// so this is measured rather than assumed: the tab highlight is 12 points high.
fn pixels_per_point(editor: &Window) -> Result<f64> {
    let file = cache_dir()?.join(format!("measure-{}.ppm", std::process::id()));
    let mut cmd = Command::new("grim");
    cmd.args(["-t", "ppm", "-s", "1", "-T", &editor.id]).arg(&file);
    let measured = run(cmd, Duration::from_secs(8))
        .ok()
        .filter(|o| o.status.success())
        .and_then(|_| tab_highlight_rows(&fs::read(&file).ok()?));
    let _ = fs::remove_file(&file);
    measured.map(|rows| rows as f64 / 12.0).ok_or_else(|| {
        "couldn't measure Studio's interface. The editor window has to be in view, with the toolbar visible.".into()
    })
}

/// Clicks a fixed place in the editor's interface.
fn press(point: (f64, f64)) -> Result<()> {
    let editor = find(Kind::Editor)?;
    let scale = pixels_per_point(&editor)?;
    click(Kind::Editor, (point.0 * scale, point.1 * scale), None, "left")?;
    sleep(Duration::from_millis(700));
    Ok(())
}

fn wine_path(path: &Path) -> String {
    format!("Z:{}", path.display().to_string().replace('/', "\\"))
}

fn no_open_dialog() -> Result<()> {
    if find(Kind::Dialog).is_ok() {
        return Err("a Studio file dialog is already open, close it first".into());
    }
    Ok(())
}

fn wait_for(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < limit {
        if done() {
            return true;
        }
        sleep(Duration::from_millis(300));
    }
    done()
}

/// Has Studio export the open place to `dest`, which must not exist yet.
pub fn export_open_place(dest: Option<PathBuf>) -> Result<PathBuf> {
    no_open_dialog()?;
    let dest = match dest {
        Some(p) if p.exists() => {
            return Err(format!(
                "{} already exists, pick a new file name",
                p.display()
            ));
        }
        Some(p) => std::path::absolute(p).map_err(|e| e.to_string())?,
        None => {
            let dir = cache_dir()?.join("live");
            fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis());
            dir.join(format!("open-place-{stamp}.vrtx"))
        }
    };
    press(ui::HOME_TAB)?;
    press(ui::EXPORT_COPY)?;
    vsctl(&["dialog", &wine_path(&dest)]).map_err(|e| {
        format!("couldn't export: {e}. Check with studio_screenshot that a place tab is selected and no popup is in the way.")
    })?;
    if !wait_for(Duration::from_secs(20), || {
        fs::metadata(&dest).is_ok_and(|m| m.len() > 5)
    }) {
        return Err(format!("Studio didn't write {}", dest.display()));
    }
    sleep(Duration::from_millis(500));
    Ok(dest)
}

/// Opens a file as a new project through the Welcome tab.
pub fn open_file(path: &Path) -> Result<()> {
    no_open_dialog()?;
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    press(ui::WELCOME_TAB)?;
    press(ui::IMPORT_FILE_LINK)?;
    vsctl(&["dialog", &wine_path(&path)]).map_err(|e| {
        format!(
            "couldn't open the file: {e}. Take a studio_screenshot: if Studio asks about unsaved changes, ask the user before answering it."
        )
    })?;
    Ok(())
}

/// Merges a file's instances into the open place with Import Project.
pub fn import_into_open_place(path: &Path) -> Result<()> {
    no_open_dialog()?;
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    press(ui::HOME_TAB)?;
    press(ui::IMPORT_PROJECT)?;
    vsctl(&["dialog", &wine_path(&path)]).map_err(|e| {
        format!("couldn't import: {e}. Check with studio_screenshot that a place tab is selected and no popup is in the way.")
    })?;
    Ok(())
}

pub fn playtest_start() -> Result<()> {
    if find(Kind::Playtest).is_ok() {
        return Err("a playtest is already running".into());
    }
    press(ui::TEST_TAB)?;
    press(ui::PLAY)?;
    if !wait_for(Duration::from_secs(45), || find(Kind::Playtest).is_ok()) {
        return Err("no playtest window appeared, take a studio_screenshot of the editor and read its Output panel".into());
    }
    // the window opens before the world has arrived from the playtest server
    sleep(Duration::from_secs(5));
    Ok(())
}

pub fn playtest_stop() -> Result<()> {
    if find(Kind::Playtest).is_err() {
        return Err("no playtest is running".into());
    }
    press(ui::TEST_TAB)?;
    press(ui::STOP)?;
    if !wait_for(Duration::from_secs(20), || find(Kind::Playtest).is_err()) {
        return Err("the playtest window is still open".into());
    }
    press(ui::HOME_TAB)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_studio_windows() {
        let json = serde_json::json!([
            { "class": "zen", "title": "x", "stableId": "1", "pid": 1, "size": [1, 1] },
            { "class": "vortexstudio.exe", "title": "Vortex Studio - v0.11.0", "stableId": "2", "pid": 2, "size": [941, 1026] },
            { "class": "vortexstudio.exe", "title": "Playtest - Vortex Studio", "stableId": "3", "pid": 3, "size": [1920, 1080] },
            { "class": "vortexstudio.exe", "title": "Save", "stableId": "4", "pid": 2, "size": [10, 10] },
        ]);
        let kinds: Vec<_> = parse_windows(&json).iter().map(|w| w.kind).collect();
        assert_eq!(kinds, [Kind::Editor, Kind::Playtest, Kind::Dialog]);
    }

    #[test]
    fn measures_the_tab_highlight() {
        let (w, h) = (90, 40);
        let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
        for y in 0..h {
            for x in 0..w {
                let tab = (6..30).contains(&y) && x < 40;
                ppm.extend(if tab { [47, 111, 224] } else { [30, 30, 34] });
            }
        }
        assert_eq!(tab_highlight_rows(&ppm), Some(24));
    }

    #[test]
    fn paths_for_wine() {
        assert_eq!(
            wine_path(Path::new("/home/a b/x.vrtx")),
            "Z:\\home\\a b\\x.vrtx"
        );
    }
}
