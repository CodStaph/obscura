//! Unified display resolution.
//!
//! Every instance starts from one resolution instead of a hardcoded
//! viewport: an explicit env override, then the persisted config file,
//! then a one-time display probe (persisted), then the historical
//! fallback. `Page::new` and the CLI screenshot default both read
//! [`unified_resolution`], so a fresh binary and a long-lived server agree.

use std::path::PathBuf;
use std::sync::OnceLock;

/// Historical engine default, used when no override, config file, or
/// display probe can supply a resolution.
pub const FALLBACK_VIEWPORT: (f32, f32) = (1280.0, 720.0);

/// Sanity bounds for any resolution we adopt or persist (CSS px).
const MIN_DIM: f32 = 1.0;
const MAX_DIM: f32 = 32_768.0;

static UNIFIED: OnceLock<(f32, f32)> = OnceLock::new();

/// The unified resolution for this process. Probed/persisted at most once;
/// later callers reuse the cached value.
pub fn unified_resolution() -> (f32, f32) {
    *UNIFIED.get_or_init(load_or_probe)
}

fn load_or_probe() -> (f32, f32) {
    if let Some(size) = env_override() {
        return size;
    }
    if let Some(size) = read_config_file(config_file()) {
        return size;
    }
    let size = probe_display().unwrap_or(FALLBACK_VIEWPORT);
    let _ = write_config_file(config_file(), size);
    size
}

/// `OBSCURA_UNIFIED_RESOLUTION=WxH` (also `W*H`, `W,H`, `W H`). The escape
/// hatch for deterministic runs: it wins over the config file and skips the
/// probe entirely.
fn env_override() -> Option<(f32, f32)> {
    let raw = std::env::var("OBSCURA_UNIFIED_RESOLUTION").ok()?;
    let (width, height) = raw.split_once(|c: char| !(c.is_ascii_digit() || c == '.'))?;
    let width = width.trim().parse::<f32>().ok()?;
    let height = height.trim().parse::<f32>().ok()?;
    Some((width, height))
}

/// One-time host-display probe. Windows reads the primary monitor through
/// user32; other platforms have no std-only probe, so the config file (or
/// the fallback) stands until one is written.
fn probe_display() -> Option<(f32, f32)> {
    #[cfg(windows)]
    {
        use std::os::raw::c_int;
        #[link(name = "user32")]
        extern "system" {
            fn GetSystemMetrics(nIndex: c_int) -> c_int;
        }
        const SM_CXSCREEN: c_int = 0;
        const SM_CYSCREEN: c_int = 1;
        let width = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        let height = unsafe { GetSystemMetrics(SM_CYSCREEN) };
        if width > 0 && height > 0 {
            return Some((width as f32, height as f32));
        }
        None
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Platform config dir + `resolution.json`:
/// Windows `%APPDATA%\obscura`, macOS `~/Library/Application Support/obscura`,
/// Linux `$XDG_CONFIG_HOME/obscura` (default `~/.config/obscura`).
fn config_file() -> Option<PathBuf> {
    let dir = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library").join("Application Support"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
    }?;
    Some(dir.join("obscura").join("resolution.json"))
}

fn read_config_file(path: Option<PathBuf>) -> Option<(f32, f32)> {
    let path = path?;
    let text = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let width = value.get("width")?.as_f64()? as f32;
    let height = value.get("height")?.as_f64()? as f32;
    is_usable(width, height).then_some((width, height))
}

fn write_config_file(path: Option<PathBuf>, size: (f32, f32)) -> std::io::Result<()> {
    let path = path.ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no config dir"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = serde_json::json!({
        "width": size.0,
        "height": size.1,
        "source": "display_probe",
        "probed_at": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    });
    std::fs::write(path, serde_json::to_vec_pretty(&body)?)
}

fn is_usable(width: f32, height: f32) -> bool {
    (MIN_DIM..=MAX_DIM).contains(&width) && (MIN_DIM..=MAX_DIM).contains(&height)
}

/// Clamp a candidate resolution dimension into the usable range, so a
/// document's own resolution requirements cannot request a absurd capture.
pub fn clamp_dimension(value: f32) -> f32 {
    value.clamp(MIN_DIM, MAX_DIM)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_config() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "obscura-resolution-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("resolution.json")
    }

    #[test]
    fn env_override_parses_common_separators() {
        for (raw, expected) in [
            ("1920x1080", (1920.0, 1080.0)),
            ("1920X720", (1920.0, 720.0)),
            ("1920*1080", (1920.0, 1080.0)),
            ("1280,720", (1280.0, 720.0)),
            ("1280 720", (1280.0, 720.0)),
        ] {
            std::env::set_var("OBSCURA_UNIFIED_RESOLUTION", raw);
            assert_eq!(env_override(), Some(expected), "{raw}");
        }
        std::env::remove_var("OBSCURA_UNIFIED_RESOLUTION");
    }

    #[test]
    fn config_file_roundtrip() {
        let path = temp_config();
        write_config_file(Some(path.clone()), (1600.0, 900.0)).unwrap();
        assert_eq!(read_config_file(Some(path.clone())), Some((1600.0, 900.0)));
        // A corrupt file is ignored rather than adopted.
        std::fs::write(&path, b"not json").unwrap();
        assert_eq!(read_config_file(Some(path.clone())), None);
        // Out-of-bounds values are rejected.
        std::fs::write(&path, br#"{"width":0,"height":900}"#).unwrap();
        assert_eq!(read_config_file(Some(path.clone())), None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn unified_resolution_honors_the_env_override() {
        std::env::set_var("OBSCURA_UNIFIED_RESOLUTION", "1024x768");
        assert_eq!(unified_resolution(), (1024.0, 768.0));
        std::env::remove_var("OBSCURA_UNIFIED_RESOLUTION");
    }

    #[test]
    #[cfg(windows)]
    fn display_probe_returns_a_usable_size() {
        if let Some(size) = probe_display() {
            assert!(is_usable(size.0, size.1), "{size:?}");
        }
    }
}
