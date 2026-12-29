#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#[cfg(windows)]
mod desktop;
mod host;
fn main() {
    if std::env::args().nth(1).as_deref() == Some("--headless") {
        if let Err(e) = host::run() {
            eprintln!("T3 Fleet host could not start: {e}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(windows)]
    if let Err(e) = desktop::run() {
        eprintln!("T3 Fleet could not start: {e}");
        std::process::exit(1);
    }
    #[cfg(not(windows))]
    eprintln!("Use t3fleet --headless /absolute/private/directory on Linux.");
}
