use std::process::Command;

use crate::emit;

const LATEST: &str = "https://github.com/burakbuilds/qtop/releases/latest";
const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// Replace this copy of qtop with the latest release, unless it is that already.
pub fn run() -> Result<(), String> {
    let check = Command::new("curl")
        .args(["-fsSIL", "--max-time", "20", LATEST])
        .output()
        .map_err(|_| "updating needs curl")?;
    if !check.status.success() {
        let reason = String::from_utf8_lossy(&check.stderr);
        return Err(format!("cannot check for updates: {}", reason.trim()));
    }
    let headers = String::from_utf8_lossy(&check.stdout);
    let latest = tagged_version(&headers).ok_or("cannot tell what the latest version is")?;
    if numbers(latest) <= numbers(CURRENT) {
        emit(format!("qtop {CURRENT} is already up to date"));
        return Ok(());
    }
    install(latest)
}

/// The latest release redirects to a page that is named after its version.
fn tagged_version(headers: &str) -> Option<&str> {
    let (_, rest) = headers.rsplit_once("/releases/tag/v")?;
    let version = rest.split_whitespace().next()?;
    numbers(version).map(|_| version)
}

fn numbers(version: &str) -> Option<Vec<u32>> {
    version.split('.').map(|n| n.parse().ok()).collect()
}

#[cfg(unix)]
fn install(latest: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::Stdio;

    let exe = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|e| format!("cannot find the installed qtop: {e}"))?;
    let dir = exe.parent().ok_or("cannot find the installed qtop")?;
    emit(format!("Updating qtop {CURRENT} to {latest}"));

    let failed = |e| format!("the update failed: {e}");
    let mut sh = Command::new("sh")
        .env("QTOP_INSTALL_DIR", dir)
        .stdin(Stdio::piped())
        .spawn()
        .map_err(failed)?;
    if let Some(mut script) = sh.stdin.take() {
        script
            .write_all(include_bytes!("../install.sh"))
            .map_err(failed)?;
    }
    if !sh.wait().map_err(failed)?.success() {
        return Err(format!("{} was not updated", exe.display()));
    }
    Ok(())
}

#[cfg(windows)]
fn install(latest: &str) -> Result<(), String> {
    emit(format!(
        "qtop {latest} is available, this is {CURRENT}. Download it from {LATEST}"
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_latest_version_comes_from_the_redirect() {
        let page = "https://github.com/burakbuilds/qtop/releases";
        let headers = format!("HTTP/2 302 \r\nlocation: {page}/tag/v0.12.3\r\n\r\nHTTP/2 200 \r\n\r\n");
        assert_eq!(tagged_version(&headers), Some("0.12.3"));
        assert_eq!(tagged_version(&format!("location: {page}\r\n")), None);
        assert_eq!(tagged_version(&format!("location: {page}/tag/vnext\r\n")), None);
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(numbers("0.1.10") > numbers("0.1.9"));
        assert!(numbers("1.0.0") > numbers("0.9.9"));
        assert!(numbers(CURRENT).is_some());
    }
}
