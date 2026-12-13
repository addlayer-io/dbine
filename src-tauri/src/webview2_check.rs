//! Windows: WebView2, which every DBine window renders with, is there. The
//! installer downloads it when it's missing; the portable exe can't, so
//! without it DBine says so and offers Microsoft's download page, instead
//! of closing without a word.

/// HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND): what the API answers when no
/// WebView2 runtime is installed.
const NOT_FOUND: i32 = 0x8007_0002_u32 as i32;

/// The WebView2 runtime is missing: the API found none (not found, or no
/// version). Any other failure is not taken as missing: DBine starts as it
/// did before this check, and WebView2 itself decides.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn runtime_missing(version: Result<String, i32>) -> bool {
    match version {
        Ok(v) => v.trim().is_empty(),
        Err(code) => code == NOT_FOUND,
    }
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
        .map_err(|e| e.code().0);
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
    fn runtime_missing_only_when_the_api_finds_none() {
        // HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND): no runtime installed.
        assert!(runtime_missing(Err(0x8007_0002_u32 as i32)));
        assert!(runtime_missing(Ok(String::new())));
        assert!(!runtime_missing(Ok("131.0.2903.70".into())));
        // Any other failure: DBine starts as before and WebView2 decides.
        assert!(!runtime_missing(Err(0x8000_4005_u32 as i32)));
    }
}
