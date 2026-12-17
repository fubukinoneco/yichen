//! Only the fixed interpreter worker can compile Wasm. Never widen the page policy.
use std::borrow::Cow;
use tauri::http::{header, Method, Request, Response, StatusCode};

const WORKER: &str = "/assets/html-vm-worker.js";
const POLICY: &str = "default-src 'none'; script-src 'wasm-unsafe-eval'; connect-src 'none'; worker-src 'none'; base-uri 'none'";

pub(crate) fn apply_worker_policy(request: &Request<Vec<u8>>, response: &mut Response<Cow<'static, [u8]>>) {
    let uri = request.uri();
    if uri.path() != WORKER { return; }
    if uri.scheme_str() != Some("tauri") || uri.authority().map(|a| a.as_str()) != Some("localhost")
        || uri.query().is_some() || request.method() != Method::GET || request.headers().contains_key(header::RANGE)
        || response.status() != StatusCode::OK
        || !response.headers().get(header::CONTENT_TYPE).and_then(|h| h.to_str().ok()).is_some_and(|mime|
            matches!(mime.split(';').next(), Some("application/javascript" | "text/javascript")))
    {
        *response.status_mut() = StatusCode::NOT_FOUND;
        *response.body_mut() = Cow::Borrowed(&[]);
        return;
    }
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_SECURITY_POLICY, header::HeaderValue::from_static(POLICY));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, header::HeaderValue::from_static("nosniff"));
    headers.insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-store"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_packaged_interpreter_receives_wasm_authority() {
        for path in [WORKER, "/index.html", "/assets/html-vm-worker.js?other"] {
            let req = Request::get(format!("tauri://localhost{path}")).body(vec![]).unwrap();
            let mut res = Response::builder().header(header::CONTENT_TYPE, "text/javascript; charset=utf-8")
                .body(Cow::Owned(vec![1])).unwrap();
            apply_worker_policy(&req, &mut res);
            assert_eq!(res.headers().contains_key(header::CONTENT_SECURITY_POLICY), path == WORKER);
            assert_eq!(res.status().is_success(), !path.contains('?'));
        }
    }
}
