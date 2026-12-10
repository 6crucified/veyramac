// SPDX-License-Identifier: GPL-3.0-only
//! Self-update from GitHub Releases.
//!
//! Each merged pull request publishes a release (`vX.Y.Z`) with `Pixel-X.Y.Z.dmg`
//! (see `.github/workflows/release.yml`). The app asks the GitHub API for the
//! latest release, and on the user's click downloads the DMG, copies Pixel.app
//! out of it, then a small shell script waits for Pixel to quit, swaps the
//! bundle in place and relaunches it.
//!
//! Development builds (`scripts/build-app.sh` without `PIXEL_VERSION`) carry a
//! `-dev` version and never check on their own; "Check now" still works.

use std::path::{Path, PathBuf};
use std::process::Command;

pub const REPO: &str = "6crucified/veyramac";
const LATEST: &str = "https://api.github.com/repos/6crucified/veyramac/releases/latest";

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub dmg_url: String,
    pub page_url: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Installing(String),
    Failed(String),
}

impl UpdateState {
    /// Keeps a found update; anything else goes back to idle.
    pub fn idle_unless_available(self) -> Self {
        match self {
            UpdateState::Available(r) => UpdateState::Available(r),
            _ => UpdateState::Idle,
        }
    }
}

/// The running app's version (Info.plist), e.g. "0.2.3" or "0.2-dev".
pub fn current_version() -> String {
    use objc2_foundation::{NSBundle, NSString};
    let b = NSBundle::mainBundle();
    b.objectForInfoDictionaryKey(&NSString::from_str("CFBundleShortVersionString"))
        .and_then(|o| o.downcast::<NSString>().ok())
        .map(|s| s.to_string())
        .unwrap_or_else(|| "0.0.0-dev".into())
}

pub fn is_dev_build() -> bool {
    current_version().contains("-dev")
}

/// "Pixel", or "Pixel Dev" for local development builds.
pub fn app_name() -> &'static str {
    if is_dev_build() { "Pixel Dev" } else { "Pixel" }
}

/// "v1.2.3" / "1.2-dev" → (1, 2, 3) / (1, 2, 0).
pub fn parse(v: &str) -> (u32, u32, u32) {
    let core = v.trim().trim_start_matches('v').split(['-', '+']).next().unwrap_or("");
    let mut it = core.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    (it.next().unwrap_or(0), it.next().unwrap_or(0), it.next().unwrap_or(0))
}

/// Is `latest` newer than `current`? A dev build counts as older than the
/// release of the same number.
pub fn is_newer(latest: &str, current: &str) -> bool {
    let (l, c) = (parse(latest), parse(current));
    l > c || (l == c && current.contains("-dev"))
}

/// Asks GitHub for the latest release. Blocking; run it off the main thread.
pub fn check() -> Result<Option<Release>, String> {
    let mut r = ureq::get(LATEST)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "Pixel-updater")
        .call()
        .map_err(|e| match e {
            ureq::Error::StatusCode(404) => "No release published yet.".to_string(),
            e => format!("Couldn't reach GitHub ({e})."),
        })?;
    let body = r.body_mut().read_to_string().map_err(|e| format!("Bad reply from GitHub ({e})."))?;
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| format!("Bad reply from GitHub ({e})."))?;
    let tag = v["tag_name"].as_str().ok_or("Release has no tag.")?.to_string();
    if !is_newer(&tag, &current_version()) {
        return Ok(None);
    }
    let dmg_url = v["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a["browser_download_url"].as_str())
        .find(|u| u.ends_with(".dmg"))
        .ok_or("The latest release has no .dmg.")?
        .to_string();
    Ok(Some(Release {
        version: tag.trim_start_matches('v').to_string(),
        dmg_url,
        page_url: v["html_url"].as_str().unwrap_or("").to_string(),
    }))
}

/// The bundle Pixel runs from (…/Pixel.app).
fn bundle_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let app = exe.parent()?.parent()?.parent()?.to_path_buf();
    (app.extension()? == "app").then_some(app)
}

fn run(cmd: &mut Command) -> Result<String, String> {
    let out = cmd.output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// Downloads the DMG and stages the new Pixel.app next to a swap script.
/// Returns the script to run once the app is about to quit. Blocking.
pub fn prepare(rel: &Release) -> Result<PathBuf, String> {
    let dest = bundle_path().ok_or("Pixel isn't running from an app bundle.")?;
    let parent = dest.parent().ok_or("No parent folder.")?;
    if run(Command::new("/bin/test").arg("-w").arg(parent)).is_err() {
        return Err(format!("Can't write to {}. Move Pixel to Applications and try again.", parent.display()));
    }
    let work = std::env::temp_dir().join(format!("pixel-update-{}", rel.version));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;

    let dmg = work.join("Pixel.dmg");
    let mut r = ureq::get(&rel.dmg_url).header("User-Agent", "Pixel-updater").call().map_err(|e| format!("Download failed ({e})."))?;
    let bytes = r.body_mut().with_config().limit(1 << 30).read_to_vec().map_err(|e| format!("Download failed ({e})."))?;
    std::fs::write(&dmg, bytes).map_err(|e| e.to_string())?;

    let mnt = work.join("mnt");
    run(Command::new("/usr/bin/hdiutil").args(["attach", "-nobrowse", "-readonly", "-noverify", "-mountpoint"]).arg(&mnt).arg(&dmg))
        .map_err(|e| format!("Couldn't open the update ({e})."))?;
    let staged = work.join("Pixel.app");
    let copied = run(Command::new("/usr/bin/ditto").arg(mnt.join("Pixel.app")).arg(&staged));
    let _ = run(Command::new("/usr/bin/hdiutil").args(["detach", "-quiet"]).arg(&mnt));
    copied.map_err(|e| format!("Couldn't copy the update ({e})."))?;
    let _ = run(Command::new("/usr/bin/xattr").args(["-cr"]).arg(&staged));

    let script = work.join("swap.sh");
    std::fs::write(&script, swap_script(std::process::id(), &staged, &dest)).map_err(|e| e.to_string())?;
    Ok(script)
}

fn q(p: &Path) -> String {
    format!("'{}'", p.display().to_string().replace('\'', "'\\''"))
}

fn swap_script(pid: u32, staged: &Path, dest: &Path) -> String {
    let old = dest.with_extension("app.old");
    format!(
        r#"#!/bin/sh
while kill -0 {pid} 2>/dev/null; do sleep 0.2; done
rm -rf {old}
if mv {dest} {old} && /usr/bin/ditto {staged} {dest}; then
  rm -rf {old}
else
  rm -rf {dest}; mv {old} {dest}
fi
/usr/bin/xattr -cr {dest} 2>/dev/null
open {dest}
"#,
        old = q(&old),
        dest = q(dest),
        staged = q(staged),
    )
}

/// Starts the swap script detached; the caller quits the app right after.
pub fn launch(script: &Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    Command::new("/bin/sh")
        .arg(script)
        .process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(parse("v0.2.3"), (0, 2, 3));
        assert_eq!(parse("0.2-dev"), (0, 2, 0));
        assert!(is_newer("v0.2.1", "0.2.0"));
        assert!(is_newer("v0.3.0", "0.2.9"));
        assert!(is_newer("v0.2.0", "0.2-dev"));
        assert!(!is_newer("v0.2.0", "0.2.0"));
        assert!(!is_newer("v0.1.9", "0.2.0"));
        assert!(is_newer("v1.0.0", "0.99.99"));
    }

    #[test]
    fn swap_script_quotes_paths() {
        let s = swap_script(42, Path::new("/tmp/x/Pixel.app"), Path::new("/Applications/It's/Pixel.app"));
        assert!(s.contains("'/Applications/It'\\''s/Pixel.app'"));
        assert!(s.contains("kill -0 42"));
    }
}
