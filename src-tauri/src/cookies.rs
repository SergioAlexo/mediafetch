//! Cookie-source diagnostics — answers "are my cookies actually reaching
//! yt-dlp?", which is otherwise invisible until a download fails.

use serde::Serialize;
use tauri::AppHandle;

use crate::binaries;
use crate::settings::Settings;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CookieCheck {
    /// "browser" | "file" | "none"
    pub source: String,
    /// Browser name or file path, for display.
    pub detail: String,
    pub ok: bool,
    /// Cookies the source yielded, when we could count them.
    pub count: Option<u32>,
    /// One-line outcome, ready to show.
    pub message: String,
    /// What to do about it, when there is something to do.
    pub hint: Option<String>,
}

/// A URL that makes yt-dlp build its cookie jar and then stop. Cookies are
/// extracted before the URL is fetched, and file:// is refused outright
/// without a security opt-in — so the probe reads the browser's cookie
/// database without sending a single request anywhere.
const PROBE_URL: &str = "file:///mediafetch-cookie-check";

pub async fn check(app: &AppHandle, settings: &Settings) -> CookieCheck {
    if !settings.cookies_file.trim().is_empty() {
        return check_file(&settings.cookies_file);
    }
    if !settings.cookies_from_browser.trim().is_empty() {
        return check_browser(app, settings.cookies_from_browser.trim()).await;
    }
    CookieCheck {
        source: "none".into(),
        detail: String::new(),
        ok: false,
        count: None,
        message: "No cookie source is set.".into(),
        hint: Some(
            "Sites that require a sign-in (Instagram profiles and posts, private or \
             age-restricted videos) need cookies. Pick a browser you're logged in with, \
             or select a cookies.txt file."
                .into(),
        ),
    }
}

/// Count the entries in a Netscape-format cookies.txt.
fn check_file(path: &str) -> CookieCheck {
    let mut check = CookieCheck {
        source: "file".into(),
        detail: path.to_string(),
        ok: false,
        count: None,
        message: String::new(),
        hint: None,
    };

    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            check.message = format!("Can't read the cookies file: {e}");
            check.hint = Some("Pick the file again — it may have been moved or deleted.".into());
            return check;
        }
    };

    // Netscape format: one cookie per line, seven tab-separated fields.
    // Comment lines start with '#' ("#HttpOnly_" is a real cookie, though).
    let count = text
        .lines()
        .filter(|l| {
            let l = l.trim();
            !l.is_empty()
                && (!l.starts_with('#') || l.starts_with("#HttpOnly_"))
                && l.split('\t').count() >= 7
        })
        .count() as u32;

    check.count = Some(count);
    if count > 0 {
        check.ok = true;
        check.message = format!("{count} cookies loaded from the file.");
    } else {
        check.message = "The file holds no cookies in Netscape format.".into();
        check.hint = Some(
            "Export it again with a cookies.txt browser extension, making sure you're \
             signed in to the site at the time."
                .into(),
        );
    }
    check
}

async fn check_browser(app: &AppHandle, browser: &str) -> CookieCheck {
    let mut check = CookieCheck {
        source: "browser".into(),
        detail: browser.to_string(),
        ok: false,
        count: None,
        message: String::new(),
        hint: None,
    };

    let _run = binaries::start_run(binaries::YTDLP).await;
    let ytdlp = match binaries::ytdlp_path(app) {
        Ok(p) => p,
        Err(e) => {
            check.message = e;
            return check;
        }
    };

    let mut cmd = tokio::process::Command::new(&ytdlp);
    cmd.env("PYTHONUTF8", "1");
    cmd.env("PYTHONIOENCODING", "utf-8");
    cmd.args([
        "--cookies-from-browser",
        browser,
        "--simulate",
        "--no-progress",
        "--encoding",
        "utf-8",
        "--",
        PROBE_URL,
    ]);
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        cmd.creation_flags(binaries::CREATE_NO_WINDOW);
    }

    let output = match cmd.output().await {
        Ok(o) => o,
        Err(e) => {
            check.message = format!("Couldn't run yt-dlp: {e}");
            return check;
        }
    };
    // The probe URL always errors at the end; only the cookie stage matters.
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let pretty = pretty_browser(browser);

    if let Some(count) = extracted_count(&text) {
        check.count = Some(count);
        check.ok = count > 0;
        check.message = if count > 0 {
            format!("{count} cookies read from {pretty}.")
        } else {
            format!("{pretty} returned no cookies.")
        };
        if count == 0 {
            check.hint = Some(format!(
                "Sign in to the site in {pretty} first, then test again."
            ));
        } else if text.contains("could not be decrypted") {
            check.hint =
                Some("Some cookies couldn't be decrypted; sign-in may still fail.".into());
        }
        return check;
    }

    // Extraction failed outright — the reason decides what the user can do.
    check.message = format!("Couldn't read cookies from {pretty}.");
    check.hint = Some(if text.contains("Could not copy") && text.contains("cookie database") {
        format!(
            "{pretty} is running and holds its cookie database locked. Close it completely \
             — including anything left in the system tray or background — then test again."
        )
    } else if text.contains("Failed to decrypt with DPAPI") {
        format!(
            "Windows blocks reading cookies from {pretty}: Chrome-based browsers (Chrome 127 \
             and newer, and the Brave/Edge builds on the same base) encrypt them so only the \
             browser itself can open them. Use Firefox instead, or export a cookies.txt file \
             with a browser extension and select it below."
        )
    } else if text.contains("could not find") {
        format!("No {pretty} profile found on this computer.")
    } else if let Some(problem) = source_problem(&text, browser) {
        problem
    } else {
        let detail = text
            .lines()
            .find(|l| l.contains("ERROR"))
            .unwrap_or("yt-dlp gave no reason")
            .trim()
            .to_string();
        detail
    });
    check
}

/// [`source_problem`] for the browser these settings hand to yt-dlp, if any
/// (a cookies.txt file wins over a browser, so then there is none).
pub fn settings_problem(error: &str, settings: &Settings) -> Option<String> {
    if !settings.cookies_file.trim().is_empty() {
        return None;
    }
    source_problem(error, &settings.cookies_from_browser)
}

/// The cookie source in Settings itself is broken: yt-dlp stopped while
/// reading the browser's cookies, before it touched the link. Returns what
/// to tell the user, or `None` when the error is about something else.
///
/// Every download fails the same way until the setting changes, and the raw
/// errors ("no such table: moz_cookies") read like a bug in the app.
pub fn source_problem(error: &str, browser: &str) -> Option<String> {
    let browser = browser.trim();
    if browser.is_empty() {
        return None;
    }
    let lower = error.to_lowercase();
    let pretty = pretty_browser(browser);
    const TURN_OFF: &str = "Public videos and playlists don't need cookies: set Settings → \
                            Cookies from browser to Off, or pick a browser you're signed in with.";

    // An empty or half-written cookies.sqlite: left behind by an uninstalled
    // browser, or a profile that was never used. yt-dlp picks the most
    // recently modified profile, so a stray one shadows the real one.
    if lower.contains("no such table: moz_cookies")
        || lower.contains("no such table: cookies")
        || lower.contains("file is not a database")
        || lower.contains("database disk image is malformed")
    {
        return Some(format!(
            "Couldn't read cookies from {pretty}: its cookie database is empty or damaged. \
             This happens when {pretty} was uninstalled or its profile was never used. \
             {TURN_OFF}"
        ));
    }
    if lower.contains("could not find") && lower.contains("cookies database") {
        return Some(format!(
            "Couldn't read cookies from {pretty}: no {pretty} profile was found on this \
             computer. {TURN_OFF}"
        ));
    }
    if lower.contains("could not copy") && lower.contains("cookie database") {
        return Some(format!(
            "{pretty} is running and holds its cookie database locked. Close it completely \
             (including anything left in the system tray), then retry. Or use a cookies.txt \
             file in Settings → Cookies instead."
        ));
    }
    if lower.contains("failed to decrypt with dpapi") {
        return Some(format!(
            "Windows blocks reading cookies from {pretty}: Chrome-based browsers encrypt them \
             so only the browser itself can open them. Export a cookies.txt file with a \
             browser extension and select it in Settings → Cookies. {TURN_OFF}"
        ));
    }
    None
}

/// "Extracted 715 cookies from firefox" -> 715
fn extracted_count(text: &str) -> Option<u32> {
    let idx = text.find("Extracted ")?;
    text[idx + "Extracted ".len()..]
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

fn pretty_browser(browser: &str) -> String {
    match browser {
        "chrome" => "Chrome".into(),
        "firefox" => "Firefox".into(),
        "edge" => "Edge".into(),
        "brave" => "Brave".into(),
        "opera" => "Opera".into(),
        "vivaldi" => "Vivaldi".into(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_firefox_profile_points_at_the_setting() {
        let msg = source_problem("ERROR: no such table: moz_cookies", "firefox").unwrap();
        assert!(msg.contains("Firefox"), "{msg}");
        assert!(msg.contains("Cookies from browser to Off"), "{msg}");
    }

    #[test]
    fn missing_profile_locked_db_and_dpapi_are_explained() {
        let missing = "ERROR: could not find firefox cookies database in C:\\Users\\x\\AppData";
        assert!(source_problem(missing, "firefox").unwrap().contains("no Firefox profile"));
        let locked = "ERROR: Could not copy Chrome cookie database. See  https://github.com/yt-dlp/yt-dlp/issues/7271";
        assert!(source_problem(locked, "brave").unwrap().starts_with("Brave is running"));
        let dpapi = "ERROR: Failed to decrypt with DPAPI. See  https://github.com/yt-dlp/yt-dlp/issues/10927";
        assert!(source_problem(dpapi, "chrome").unwrap().contains("cookies.txt"));
    }

    #[test]
    fn other_errors_and_no_browser_are_left_alone() {
        assert!(source_problem("ERROR: [youtube] abc: Video unavailable", "firefox").is_none());
        assert!(source_problem("ERROR: no such table: moz_cookies", "").is_none());
    }

    #[test]
    fn a_cookies_file_means_the_browser_is_not_used() {
        let mut settings = Settings {
            cookies_from_browser: "firefox".into(),
            ..Settings::default()
        };
        let err = "ERROR: no such table: moz_cookies";
        assert!(settings_problem(err, &settings).is_some());
        settings.cookies_file = "C:/c.txt".into();
        assert!(settings_problem(err, &settings).is_none());
    }
}
