#[cfg(not(target_os = "android"))]
fn main() {
    watchr_rust::run_desktop();
}

#[cfg(target_os = "android")]
fn main() {}
