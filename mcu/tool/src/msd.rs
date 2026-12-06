//! Flashing through the ST-Link mass-storage drive of NUCLEO/Discovery boards:
//! the ST-Link shows a small USB drive (label `NOD_F401RE`, `NODE_F411RE`…)
//! with `DETAILS.TXT` and `MBED.HTM`; copying a .bin to it programs the chip
//! at 0x08000000 and resets it. A failure leaves `FAIL.TXT` on the drive.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn is_stlink_drive(root: &Path) -> bool {
    root.join("DETAILS.TXT").is_file() && root.join("MBED.HTM").is_file()
}

/// Candidate mount points / drive letters.
pub fn roots() -> Vec<PathBuf> {
    let mut v = vec![];
    if cfg!(windows) {
        for c in b'D'..=b'Z' {
            v.push(PathBuf::from(format!("{}:\\", c as char)));
        }
    } else {
        let user = std::env::var("USER").unwrap_or_default();
        for base in [format!("/media/{}", user), format!("/run/media/{}", user), "/media".into(), "/mnt".into()] {
            if let Ok(rd) = std::fs::read_dir(&base) {
                for e in rd.flatten() {
                    v.push(e.path());
                }
            }
        }
    }
    v
}

/// ST-Link drives found (root path, board name from MBED.HTM or the folder name).
pub fn find() -> Vec<(PathBuf, String)> {
    roots()
        .into_iter()
        .filter(|r| is_stlink_drive(r))
        .map(|r| {
            let label = r.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let label = if label.is_empty() { board_hint(&r) } else { label };
            (r, label)
        })
        .collect()
}

/// The board name from the mbed redirect URL in MBED.HTM, if any.
fn board_hint(root: &Path) -> String {
    let html = std::fs::read_to_string(root.join("MBED.HTM")).unwrap_or_default();
    if let Some(i) = html.find("/platforms/") {
        let rest = &html[i + 11..];
        let end = rest.find(|c: char| c == '/' || c == '"' || c == '?').unwrap_or(rest.len());
        return rest[..end].to_string();
    }
    for (code, name) in [("0720", "NUCLEO-F401RE"), ("0740", "NUCLEO-F411RE"), ("0700", "NUCLEO-F103RB"), ("0796", "NUCLEO-F429ZI")] {
        if html.contains(&format!("code={}", code)) {
            return name.into();
        }
    }
    "ST-Link drive".into()
}

/// `--drive D:` / `D` / `/media/me/NOD_F401RE`.
pub fn drive_path(arg: &str) -> PathBuf {
    let a = arg.trim();
    if a.len() == 1 && a.chars().all(|c| c.is_ascii_alphabetic()) {
        return PathBuf::from(format!("{}:\\", a.to_ascii_uppercase()));
    }
    if a.len() == 2 && a.ends_with(':') {
        return PathBuf::from(format!("{}\\", a.to_ascii_uppercase()));
    }
    PathBuf::from(a)
}

pub fn resolve(drive: Option<&str>) -> Result<PathBuf, String> {
    if let Some(d) = drive {
        let p = drive_path(d);
        if !is_stlink_drive(&p) {
            return Err(format!("{} is not an ST-Link drive (no DETAILS.TXT / MBED.HTM)", p.display()));
        }
        return Ok(p);
    }
    let found = find();
    match found.len() {
        0 => Err("no ST-Link drive found (is the NUCLEO plugged in? its drive is labelled NOD_xxx / NODE_xxx; or pass --drive E:)".into()),
        1 => Ok(found[0].0.clone()),
        _ => Err(format!(
            "several ST-Link drives: {} (pick one with --drive)",
            found.iter().map(|(p, _)| p.display().to_string()).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// Copies `bin` to the drive and waits until the ST-Link has programmed it.
pub fn flash(drive: &Path, name: &str, bin: &[u8]) -> Result<(), String> {
    let dest = drive.join(name);
    {
        let mut f = std::fs::File::create(&dest).map_err(|e| format!("{}: {}", dest.display(), e))?;
        f.write_all(bin).map_err(|e| format!("{}: {}", dest.display(), e))?;
        f.sync_all().map_err(|e| format!("{}: {}", dest.display(), e))?;
    }
    // The ST-Link programs the chip, then the drive goes away and comes back
    // (re-mounted, without our file). Wait for that, then look for FAIL.TXT.
    let start = Instant::now();
    let mut gone = false;
    loop {
        std::thread::sleep(Duration::from_millis(250));
        let present = is_stlink_drive(drive);
        let ours = dest.exists();
        if !present {
            gone = true;
        }
        if present && (gone || !ours) && start.elapsed() > Duration::from_millis(750) {
            break;
        }
        if start.elapsed() > Duration::from_secs(25) {
            if gone {
                return Err("the ST-Link drive did not come back after programming".into());
            }
            // never saw it disappear: some firmware versions only refresh the listing
            break;
        }
    }
    std::thread::sleep(Duration::from_millis(300));
    let fail = drive.join("FAIL.TXT");
    if let Ok(t) = std::fs::read_to_string(&fail) {
        return Err(format!("the ST-Link reported a failure (FAIL.TXT): {}", t.trim()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_args() {
        assert_eq!(drive_path("d"), PathBuf::from("D:\\"));
        assert_eq!(drive_path("E:"), PathBuf::from("E:\\"));
        assert_eq!(drive_path("/media/x/NOD_F401RE"), PathBuf::from("/media/x/NOD_F401RE"));
    }

    #[test]
    fn detects_a_fake_drive() {
        let d = std::env::temp_dir().join(format!("fogu-mcu-msd-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert!(!is_stlink_drive(&d));
        std::fs::write(d.join("DETAILS.TXT"), "Version: 0221").unwrap();
        std::fs::write(d.join("MBED.HTM"), "<meta http-equiv=\"refresh\" content=\"0; URL=http://mbed.org/device/?code=0720\"/>").unwrap();
        assert!(is_stlink_drive(&d));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
