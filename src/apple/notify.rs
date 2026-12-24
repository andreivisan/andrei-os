//! A sound and a banner from macOS itself, so the focus timer is noticed with
//! no AndreiOS window open and without asking the browser for permission.

use std::process::Stdio;

use tokio::process::Command;

/// The texts are arguments, never part of the script.
const SCRIPT: &str = "on run argv
    display notification (item 2 of argv) with title (item 1 of argv)
end run";

pub fn ring(title: &str, text: &str, sound: bool) {
    let mut all = vec![];
    let mut banner = Command::new("/usr/bin/osascript");
    banner.args(["-e", SCRIPT, title, text]);
    all.push(banner);
    if sound {
        let mut chime = Command::new("/usr/bin/afplay");
        chime.arg("/System/Library/Sounds/Glass.aiff");
        all.push(chime);
    }
    for mut c in all {
        c.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match c.spawn() {
            // wait for it, or it stays behind as a zombie
            Ok(mut child) => drop(tokio::spawn(async move { child.wait().await })),
            Err(e) => tracing::warn!("cannot announce the focus timer: {e}"),
        }
    }
}
