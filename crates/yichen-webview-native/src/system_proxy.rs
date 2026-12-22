//! Read-only access to the current Windows user's Internet Settings.

use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, GlobalFree, HGLOBAL},
        Networking::WinHttp::{WinHttpGetIEProxyConfigForCurrentUser, WINHTTP_CURRENT_USER_IE_PROXY_CONFIG},
    },
    core::{HRESULT, PWSTR},
};

#[derive(Default)]
pub struct SystemProxySettings {
    pub server: Option<String>,
    pub bypass: Option<String>,
    pub auto_detect: bool,
    pub has_config_script: bool,
}

pub fn read_current_user() -> Result<SystemProxySettings, &'static str> {
    let mut config = WINHTTP_CURRENT_USER_IE_PROXY_CONFIG::default();
    // SAFETY: the out pointer is live and all three output pointers start null.
    let result = unsafe { WinHttpGetIEProxyConfigForCurrentUser(&mut config) };
    let server = ProxyString(config.lpszProxy);
    let bypass = ProxyString(config.lpszProxyBypass);
    let script = ProxyString(config.lpszAutoConfigUrl);
    if let Err(error) = result {
        if error.code() == HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0) {
            return Ok(SystemProxySettings::default());
        }
        return Err("system_proxy_unavailable");
    }
    Ok(SystemProxySettings {
        server: server.read()?,
        bypass: bypass.read()?,
        auto_detect: config.fAutoDetect.as_bool(),
        has_config_script: script.read()?.is_some(),
    })
}

struct ProxyString(PWSTR);

impl ProxyString {
    fn read(&self) -> Result<Option<String>, &'static str> {
        if self.0.is_null() { return Ok(None); }
        // SAFETY: Windows returns an owned, NUL-terminated UTF-16 allocation.
        let value = unsafe { self.0.as_wide() };
        if value.is_empty() { return Ok(None); }
        if value.len() > 8192 { return Err("system_proxy_invalid"); }
        String::from_utf16(value).map(Some).map_err(|_| "system_proxy_invalid")
    }
}

impl Drop for ProxyString {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: WinHTTP transfers these allocations to the caller for GlobalFree.
            let _ = unsafe { GlobalFree(Some(HGLOBAL(self.0.as_ptr().cast()))) };
        }
    }
}
