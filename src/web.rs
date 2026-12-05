//! Assets on the user's Vortex account, through the same API the
//! create.playvortex.io pages call.
//!
//! The login is the `session_token` cookie of playvortex.io in the Zen browser.
//! Only that one cookie is read, each time it is needed. It goes to curl on
//! stdin (never on a command line), only to `https://playvortex.io`, and is
//! never printed or stored. `VORTEX_COOKIES_DB` can point at another
//! Firefox-style `cookies.sqlite`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

const BASE: &str = "https://playvortex.io";
const SIGN_IN: &str = "sign in at https://create.playvortex.io in the Zen browser, then try again";
const MB: u64 = 1024 * 1024;

/// What can be listed, and the path that lists it.
pub fn list_path(kind: &str) -> Result<&'static str, String> {
    match kind {
        "images" => Ok("/api/creator/assets/images"),
        "models" => Ok("/api/creator/assets"),
        "sounds" => Ok("/api/creator/assets/sounds"),
        _ => Err(format!("kind must be images, models or sounds, not {kind}")),
    }
}

fn cookie_databases() -> Vec<PathBuf> {
    if let Some(path) = std::env::var_os("VORTEX_COOKIES_DB") {
        return vec![path.into()];
    }
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    [".config/zen", ".zen"]
        .iter()
        .filter_map(|dir| std::fs::read_dir(home.join(dir)).ok())
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path().join("cookies.sqlite")))
        .filter(|path| path.is_file())
        .collect()
}

/// A cookie value that is safe to put in a curl config line.
fn is_token(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

fn session() -> Result<String, String> {
    let mut newest: Option<(i64, String)> = None;
    for db in cookie_databases() {
        let Some(path) = db.to_str() else { continue };
        let escaped = path.replace('%', "%25").replace('?', "%3f").replace('#', "%23");
        // immutable: the running browser holds a lock on the file
        let out = Command::new("sqlite3")
            .args(["-readonly", "-separator", "\t"])
            .arg(format!("file:{escaped}?immutable=1"))
            .arg(
                "select lastAccessed, value from moz_cookies \
                 where host = '.playvortex.io' and name = 'session_token' \
                 order by lastAccessed desc limit 1",
            )
            .stderr(Stdio::null())
            .output()
            .map_err(|e| format!("sqlite3 is needed to read the browser login: {e}"))?;
        let text = String::from_utf8_lossy(&out.stdout);
        let Some((used, value)) = text.trim().split_once('\t') else {
            continue;
        };
        let used = used.parse().unwrap_or(0);
        if is_token(value) && newest.as_ref().is_none_or(|(best, _)| used > *best) {
            newest = Some((used, value.to_string()));
        }
    }
    newest
        .map(|(_, value)| value)
        .ok_or_else(|| format!("no Vortex login found, {SIGN_IN}"))
}

/// Checks a file before it is sent anywhere: the right type and not too big.
pub fn check_upload(path: &Path, extensions: &[&str], limit_mb: u64) -> Result<(), String> {
    let shown = path.display();
    let text = path.to_str().ok_or("the path isn't valid UTF-8")?;
    if text.contains(['"', '\\', '\n', '\r', ';']) {
        return Err(format!("{shown}: rename the file, it has characters curl can't pass on"));
    }
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !extensions.contains(&extension.as_str()) {
        return Err(format!("{shown}: expected a .{} file", extensions.join(", .")));
    }
    let meta = std::fs::metadata(path).map_err(|e| format!("{shown}: {e}"))?;
    if !meta.is_file() || meta.len() > limit_mb * MB {
        return Err(format!("{shown}: must be a file of at most {limit_mb} MB"));
    }
    Ok(())
}

/// GET, or a multipart POST when `files` (field name, path) isn't empty.
pub fn request(path: &str, files: &[(&str, &Path)]) -> Result<Value, String> {
    let mut config = format!(
        "url = \"{BASE}{path}\"\nheader = \"Cookie: session_token={}\"\n",
        session()?
    );
    for (field, file) in files {
        let file = file.to_str().ok_or("the path isn't valid UTF-8")?;
        config.push_str(&format!("form = \"{field}=@\\\"{file}\\\"\"\n"));
    }
    // no --location: a redirect must not carry the cookie elsewhere
    let mut curl = Command::new("curl")
        .args(["--silent", "--show-error", "--proto", "=https", "--max-time", "180"])
        .args(["--user-agent", "vortexstudio-mcp", "--write-out", "\n%{http_code}"])
        .args(["--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("curl is needed: {e}"))?;
    curl.stdin
        .take()
        .ok_or("curl has no stdin")?
        .write_all(config.as_bytes())
        .map_err(|e| e.to_string())?;
    let out = curl.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("curl: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    reply(&String::from_utf8_lossy(&out.stdout))
}

/// Splits curl's output into body and status code.
fn reply(output: &str) -> Result<Value, String> {
    let (body, code) = output.rsplit_once('\n').ok_or("empty reply")?;
    let json: Option<Value> = serde_json::from_str(body).ok();
    let detail = json
        .as_ref()
        .and_then(|j| j.get("detail"))
        .map(|d| d.as_str().map_or_else(|| d.to_string(), str::to_string));
    match code.trim() {
        "200" | "201" => json.ok_or_else(|| "the reply wasn't JSON".to_string()),
        "401" => Err(format!("not signed in, {SIGN_IN}")),
        code => Err(format!(
            "Vortex answered {code}: {}",
            detail.unwrap_or_else(|| "no details".to_string())
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_replies() {
        assert_eq!(reply("{\"a\":1}\n200").unwrap()["a"], 1);
        assert!(reply("{\"detail\":\"Max 50\"}\n400").unwrap_err().contains("Max 50"));
        assert!(reply("{}\n401").unwrap_err().contains("not signed in"));
    }

    #[test]
    fn refuses_unsafe_uploads() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("a.png");
        std::fs::write(&image, b"x").unwrap();
        assert!(check_upload(&image, &["png"], 1).is_ok());
        let secret = dir.path().join("session.json");
        std::fs::write(&secret, b"x").unwrap();
        assert!(check_upload(&secret, &["png"], 1).is_err());
        assert!(!is_token("a\"\nurl = x"));
    }
}
