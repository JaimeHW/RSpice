//! The runtime command platform.
//!
//! Which platform's bindings apply — desktop, browser, tablet, or phone, and
//! a Mac's own of the first two — determined from the host rather than the
//! build target, since a browser build may be running on any of them.

use egui::os::OperatingSystem;

use crate::state::command_catalog::CommandPlatform;
use crate::workbench::state::WidthClass;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(
    dead_code,
    reason = "all host variants are exercised in tests but only one is constructed per target"
)]
enum RuntimeHost {
    Browser,
    NativeDesktop,
    NativeMobile,
}

pub fn runtime_command_platform(ctx: &egui::Context) -> CommandPlatform {
    command_platform_for_host(RuntimeHost::current(), ctx.content_rect().width(), ctx.os())
}

fn command_platform_for_host(
    host: RuntimeHost,
    viewport_width: f32,
    os: OperatingSystem,
) -> CommandPlatform {
    match host {
        // Browser-reserved shortcuts remain Browser at every responsive width.
        RuntimeHost::Browser if os.is_mac() => CommandPlatform::MacBrowser,
        RuntimeHost::Browser => CommandPlatform::Browser,
        // A narrow desktop window is still a desktop host.
        RuntimeHost::NativeDesktop if os.is_mac() => CommandPlatform::Mac,
        RuntimeHost::NativeDesktop => CommandPlatform::Desktop,
        RuntimeHost::NativeMobile => match WidthClass::for_width(viewport_width) {
            WidthClass::Phone => CommandPlatform::Phone,
            WidthClass::Tablet | WidthClass::Desktop | WidthClass::Wide => CommandPlatform::Tablet,
        },
    }
}

impl RuntimeHost {
    const fn current() -> Self {
        #[cfg(target_arch = "wasm32")]
        {
            Self::Browser
        }
        #[cfg(all(
            not(target_arch = "wasm32"),
            any(target_os = "android", target_os = "ios")
        ))]
        {
            Self::NativeMobile
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
        {
            Self::NativeDesktop
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_and_responsive_authorities_are_not_conflated() {
        use OperatingSystem::{IOS, Mac, Nix, Windows};
        for (host, width, os, platform) in [
            (
                RuntimeHost::Browser,
                390.0,
                Windows,
                CommandPlatform::Browser,
            ),
            (RuntimeHost::Browser, 1_440.0, Nix, CommandPlatform::Browser),
            (
                RuntimeHost::Browser,
                1_440.0,
                Mac,
                CommandPlatform::MacBrowser,
            ),
            (
                RuntimeHost::Browser,
                1_024.0,
                IOS,
                CommandPlatform::MacBrowser,
            ),
            (
                RuntimeHost::NativeDesktop,
                390.0,
                Windows,
                CommandPlatform::Desktop,
            ),
            (
                RuntimeHost::NativeDesktop,
                390.0,
                Nix,
                CommandPlatform::Desktop,
            ),
            (RuntimeHost::NativeDesktop, 390.0, Mac, CommandPlatform::Mac),
            (
                RuntimeHost::NativeMobile,
                560.0,
                IOS,
                CommandPlatform::Phone,
            ),
            (
                RuntimeHost::NativeMobile,
                561.0,
                IOS,
                CommandPlatform::Tablet,
            ),
        ] {
            assert_eq!(command_platform_for_host(host, width, os), platform);
        }
    }
}
