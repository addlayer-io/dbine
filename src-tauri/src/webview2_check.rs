//! Windows: WebView2, which every DBine window renders with, is there. The
//! installer downloads it when it's missing; the portable exe can't, so
//! without it DBine says so and offers Microsoft's download page, instead
//! of closing without a word.

/// The WebView2 runtime is missing: the API failed or reported no version.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn runtime_missing(version: Result<String, ()>) -> bool {
    !version.is_ok_and(|v| !v.trim().is_empty())
}

/// What the dialog says, in Spanish like every backend message: the user's
/// language comes from web/src/locales/<lang>/backend.json.
#[cfg(windows)]
const MESSAGE: &str = "DBine necesita Microsoft Edge WebView2, que no está instalado en esta computadora. ¿Abrir la página de descarga de Microsoft?";

#[cfg(windows)]
const DOWNLOAD: &str = "https://developer.microsoft.com/microsoft-edge/webview2/";

/// True when DBine can start. Otherwise it has shown the dialog (and, on
/// Yes, opened the download page) and DBine should exit. In the system's
/// language: the saved one needs the app's state, which doesn't exist yet.
#[cfg(windows)]
pub fn ensure_runtime() -> bool {
    use webview2_com::Microsoft::Web::WebView2::Win32::GetAvailableCoreWebView2BrowserVersionString;
    use windows::core::{HSTRING, PCWSTR, PWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_ICONWARNING, MB_YESNO, SW_SHOWNORMAL,
    };

    let mut info = PWSTR::null();
    let found = unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut info) }
        .map(|()| webview2_com::take_pwstr(info))
        .map_err(|_| ());
    if !runtime_missing(found) {
        return true;
    }
    let lang = crate::tasks::i18n::system_language();
    let text = HSTRING::from(crate::tasks::i18n::translate(&lang, MESSAGE));
    let answer = unsafe {
        MessageBoxW(
            None,
            &text,
            &HSTRING::from("DBine"),
            MB_YESNO | MB_ICONWARNING,
        )
    };
    if answer == IDYES {
        unsafe {
            ShellExecuteW(
                None,
                &HSTRING::from("open"),
                &HSTRING::from(DOWNLOAD),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_missing_when_the_api_fails_or_has_no_version() {
        assert!(runtime_missing(Err(())));
        assert!(runtime_missing(Ok(String::new())));
        assert!(!runtime_missing(Ok("131.0.2903.70".into())));
    }
}
