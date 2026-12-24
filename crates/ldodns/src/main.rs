#![windows_subsystem = "windows"]
#![allow(missing_docs)]

fn main() {
    if let Err(err) = ldodns_app::run() {
        eprintln!("ldodns: {err:#}");
        std::process::exit(1);
    }
}
