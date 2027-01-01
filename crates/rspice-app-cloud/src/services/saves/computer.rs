//! What a version in the cloud calls the computer that saved it.

use rspice_cloud_client::contract::MAX_COMPUTER_NAME;

/// The name of this computer on its network, or the browser that RSpice runs
/// in.
pub fn name() -> String {
    #[cfg(not(target_arch = "wasm32"))]
    let name = crate::io::durable_file::open_lease::this_machine();
    #[cfg(target_arch = "wasm32")]
    let name = web_sys::window()
        .and_then(|window| window.navigator().user_agent().ok())
        .map(|agent| browser(&agent))
        .unwrap_or_default();
    let name: String = name.trim().chars().take(MAX_COMPUTER_NAME).collect();
    match name.is_empty() {
        true if cfg!(target_arch = "wasm32") => "A browser".to_owned(),
        true => "A computer".to_owned(),
        false => name,
    }
}

/// "Chrome on Windows", from what a browser says of itself.
#[cfg(any(target_arch = "wasm32", test))]
fn browser(agent: &str) -> String {
    // Each of them also names those that come after it here.
    let browsers = [
        ("Edg", "Edge"),
        ("OPR/", "Opera"),
        ("Firefox/", "Firefox"),
        ("FxiOS/", "Firefox"),
        ("Chrome/", "Chrome"),
        ("CriOS/", "Chrome"),
        ("Safari/", "Safari"),
    ];
    let systems = [
        ("Windows", "Windows"),
        ("Android", "Android"),
        ("iPhone", "iPhone"),
        ("iPad", "iPad"),
        ("Mac OS X", "Mac"),
        ("CrOS", "ChromeOS"),
        ("Linux", "Linux"),
    ];
    let named = |names: &[(&str, &'static str)]| {
        (names.iter())
            .find(|(mark, _)| agent.contains(mark))
            .map(|(_, name)| *name)
    };
    let browser = named(&browsers).unwrap_or("A browser");
    match named(&systems) {
        Some(system) => format!("{browser} on {system}"),
        None => browser.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_browser_is_named_by_itself_and_not_by_those_it_resembles() {
        let windows = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like \
                       Gecko) Chrome/141.0.0.0 Safari/537.36";
        assert_eq!(browser(windows), "Chrome on Windows");
        assert_eq!(
            browser(&format!("{windows} Edg/141.0.0.0")),
            "Edge on Windows"
        );
        let mac = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, \
                   like Gecko) Version/18.5 Safari/605.1.15";
        assert_eq!(browser(mac), "Safari on Mac");
        let phone = "Mozilla/5.0 (Linux; Android 15; Pixel 9) AppleWebKit/537.36 (KHTML, like \
                     Gecko) Chrome/141.0.0.0 Mobile Safari/537.36";
        assert_eq!(browser(phone), "Chrome on Android");
        assert_eq!(browser("curl/8"), "A browser");
    }
}
