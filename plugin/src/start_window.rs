//! The start window once got our login by a package with a changed copy of the game's page library. That never showed
//! in the real game (29 December 2026). Now `page.rs` does it without any file; here an old file is taken away.

use crate::log;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

/// The package, and what was left when writing it was cut short.
const FILES: [&str; 2] = ["OpenSCP_StartWindow.package", "OpenSCP_StartWindow.new"];

/// Only ours, by its name. While the game has it open it stays, and goes in a later start.
pub fn remove(game: &Path) {
    for name in FILES {
        match fs::remove_file(game.join("SimCityData").join(name)) {
            Ok(()) => log::event("old_start_window_file", "removed"),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => log::event("old_start_window_file", format_args!("stays {}", e.raw_os_error().unwrap_or(0))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ours_is_taken_away() {
        let game = std::env::temp_dir().join(format!("openregions-start-window-{}", std::process::id()));
        let data = game.join("SimCityData");
        fs::create_dir_all(&data).unwrap();
        for name in FILES.iter().chain(&["OpenSCP_ServerName.package", "SimCity_App.package"]) {
            fs::write(data.join(name), b"x").unwrap();
        }
        remove(&game);
        remove(&game);
        let mut left: Vec<_> = fs::read_dir(&data).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["OpenSCP_ServerName.package", "SimCity_App.package"]);
        fs::remove_dir_all(game).unwrap();
    }
}
