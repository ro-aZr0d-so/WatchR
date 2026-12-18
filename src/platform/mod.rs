//! OS-specific abstractions for paths, permissions, windowing, desktop helpers and self-updates.

pub mod desktop;
pub mod paths;
pub mod permissions;
pub mod updater;
pub mod window;

#[cfg(target_os = "android")]
pub mod android;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "windows")]
pub mod windows;

#[allow(dead_code)]
pub fn platform_os() -> &'static str {
    #[cfg(target_os = "linux")]
    {
        "linux"
    }
    #[cfg(target_os = "windows")]
    {
        "windows"
    }
    #[cfg(target_os = "macos")]
    {
        "macos"
    }
    #[cfg(target_os = "android")]
    {
        "android"
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "windows",
        target_os = "macos",
        target_os = "android"
    )))]
    {
        std::env::consts::OS
    }
}

pub fn platform_arch() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    {
        "x86_64"
    }
    #[cfg(target_arch = "aarch64")]
    {
        "aarch64"
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        std::env::consts::ARCH
    }
}

pub fn is_touch_device() -> bool {
    #[cfg(target_os = "android")]
    {
        !is_tv_mode()
    }
    #[cfg(not(target_os = "android"))]
    {
        false
    }
}

pub fn is_tv_mode() -> bool {
    if std::env::var_os("WATCHR_TV_MODE").is_some_and(|v| v == "1" || v == "true") {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        linux::is_steam_deck_gaming_mode()
    }
    #[cfg(target_os = "android")]
    {
        android::is_android_tv()
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        false
    }
}

/// Performs non-blocking OS startup housekeeping (e.g. removing `.old` binaries on Windows).
pub fn startup_cleanup() {
    #[cfg(target_os = "windows")]
    windows::cleanup_old_binary();
}
