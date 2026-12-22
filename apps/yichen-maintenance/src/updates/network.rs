//! Installation-local routing policy for the GitHub release client only.

use std::{collections::BTreeMap, ffi::OsString, fs, io::{ErrorKind, Read}, net::{Ipv4Addr, Ipv6Addr},
    path::{Path, PathBuf}, sync::Mutex};

use reqwest::{Proxy, Url, blocking::ClientBuilder};
use serde::{Deserialize, Serialize};

use crate::{DataWriterLease, MaintenanceResult, managed::ManagedContext, tree};

const POLICY_FILE: &str = "update-network-v1.json";
const POLICY_STAGING: &str = "update-network-v1.staging";
const MAX_POLICY_BYTES: u64 = 64 * 1024;
const PREFERENCE_UNAVAILABLE: &str = "maintenance.network.preference_unavailable";
const PREFERENCE_CHANGED: &str = "maintenance.network.preference_changed";
const PROXY_INVALID: &str = "maintenance.network.proxy_invalid";
pub(super) const SYSTEM_PROXY_UNAVAILABLE: &str = "maintenance.network.system_proxy_unavailable";
static SAVE: Mutex<()> = Mutex::new(());

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum NetworkPolicy {
    Direct {},
    System {
        // An unset preference snapshots whether THIS launch inherited a proxy.
        // Neither value is a stored choice. An explicit System has no marker.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inherited: Option<bool>,
    },
    Manual { proxy_url: String },
}

impl NetworkPolicy {
    fn normalize(self, allow_inherited: bool) -> MaintenanceResult<Self> {
        match self {
            Self::System { inherited: Some(_) } if !allow_inherited => Err(PROXY_INVALID.into()),
            Self::Manual { proxy_url } => {
                let endpoint = parse_proxy(&proxy_url, true)?;
                let host = endpoint.host_str().ok_or(PROXY_INVALID)?;
                let port = endpoint.port_or_known_default().ok_or(PROXY_INVALID)?;
                Ok(Self::Manual { proxy_url: format!("{}://{host}:{port}", endpoint.scheme()) })
            }
            policy => Ok(policy),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyRecord {
    schema_version: u8,
    writer_installation: String,
    installations: BTreeMap<String, NetworkPolicy>,
}

fn data_scope(context: &ManagedContext) -> MaintenanceResult<Option<PathBuf>> {
    match fs::symlink_metadata(&context.data_root) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(PREFERENCE_UNAVAILABLE.into()),
        Ok(_) => tree::canonical_root(&context.data_root).map(Some).map_err(|_| PREFERENCE_UNAVAILABLE.into()),
    }
}

fn read_record(data: &Path) -> MaintenanceResult<PolicyRecord> {
    let path = data.join(POLICY_FILE);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(PolicyRecord { schema_version: 1, writer_installation: String::new(), installations: BTreeMap::new() });
        }
        Err(_) => return Err(PREFERENCE_UNAVAILABLE.into()),
        Ok(_) => {}
    }
    let file = crate::manifest::fast_program::open_bound_file(&path).map_err(|_| PREFERENCE_UNAVAILABLE)?;
    let mut bytes = Vec::new();
    file.take(MAX_POLICY_BYTES + 1).read_to_end(&mut bytes).map_err(|_| PREFERENCE_UNAVAILABLE)?;
    decode_record(&bytes)
}

fn decode_record(bytes: &[u8]) -> MaintenanceResult<PolicyRecord> {
    if bytes.len() as u64 > MAX_POLICY_BYTES { return Err(PREFERENCE_UNAVAILABLE.into()); }
    let mut record: PolicyRecord = serde_json::from_slice(bytes).map_err(|_| PREFERENCE_UNAVAILABLE)?;
    if record.schema_version != 1 || !record.installations.contains_key(&record.writer_installation) {
        return Err(PREFERENCE_UNAVAILABLE.into());
    }
    for (installation, policy) in &mut record.installations {
        if !crate::manifest::lower_hex(installation, 64) { return Err(PREFERENCE_UNAVAILABLE.into()); }
        *policy = policy.clone().normalize(false).map_err(|_| PREFERENCE_UNAVAILABLE)?;
    }
    Ok(record)
}

fn encode_record(record: &PolicyRecord) -> MaintenanceResult<Vec<u8>> {
    let bytes = serde_json::to_vec(record).map_err(|_| PREFERENCE_UNAVAILABLE)?;
    if bytes.len() as u64 > MAX_POLICY_BYTES { return Err(PREFERENCE_UNAVAILABLE.into()); }
    Ok(bytes)
}

fn stored(context: &ManagedContext) -> MaintenanceResult<Option<NetworkPolicy>> {
    let Some(data) = data_scope(context)? else { return Ok(None); };
    let binding = crate::installation_digest(&context.installation_root);
    Ok(read_record(&data)?.installations.remove(&binding))
}

fn environment_proxy() -> Option<OsString> {
    ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"].into_iter()
        .find_map(|key| std::env::var_os(key).filter(|value| !value.is_empty()))
}

pub fn get(context: &ManagedContext) -> MaintenanceResult<NetworkPolicy> {
    Ok(effective_policy(stored(context)?))
}

fn effective_policy(stored: Option<NetworkPolicy>) -> NetworkPolicy {
    stored.unwrap_or_else(|| NetworkPolicy::System { inherited: Some(environment_proxy().is_some()) })
}

pub fn set(context: &ManagedContext, writer: &DataWriterLease, expected: NetworkPolicy, policy: NetworkPolicy) -> MaintenanceResult<NetworkPolicy> {
    save_attempt(context, writer, expected, policy, &crate::transaction::new_session_id(), #[cfg(test)] None)
}

fn stage_name(binding: &str, attempt: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("{binding}:{attempt}").as_bytes());
    format!("{digest:x}.next.json")
}

fn save_attempt(context: &ManagedContext, writer: &DataWriterLease, expected: NetworkPolicy, policy: NetworkPolicy,
    attempt: &str, #[cfg(test)] interrupt_after: Option<usize>) -> MaintenanceResult<NetworkPolicy> {
    let expected = expected.normalize(true)?;
    let policy = policy.normalize(false)?;
    let _save = SAVE.lock().map_err(|_| PREFERENCE_UNAVAILABLE)?;
    let data = data_scope(context)?.ok_or(PREFERENCE_UNAVAILABLE)?;
    if !writer.owns_root(&data) { return Err(PREFERENCE_UNAVAILABLE.into()); }
    #[cfg(windows)]
    let root = yichen_file_native::NativeDirectory::open_trusted(&data).map_err(|_| PREFERENCE_UNAVAILABLE)?;
    crate::activation::require_no_pending(&data).map_err(|_| PREFERENCE_UNAVAILABLE)?;
    let published = read_record(&data)?;
    let binding = crate::installation_digest(&context.installation_root);
    if effective_policy(published.installations.get(&binding).cloned()) != expected { return Err(PREFERENCE_CHANGED.into()); }
    let mut next = published.clone();
    next.writer_installation = binding.clone();
    let name = stage_name(&binding, attempt);
    next.installations.insert(binding, policy.clone());
    let bytes = encode_record(&next)?;

    // Even an empty or torn stage is never an authority, and is never reused
    // or removed by a later writer, including a different installation.
    let stage_root = data.join(POLICY_STAGING);
    let staging = stage_root.join(&name);
    let target = data.join(POLICY_FILE);
    let create = match fs::symlink_metadata(&stage_root) {
        Err(error) if error.kind() == ErrorKind::NotFound => true,
        Ok(_) => false,
        Err(_) => return Err(PREFERENCE_UNAVAILABLE.into()),
    };
    #[cfg(windows)]
    let stages = if create {
        root.create_directory(POLICY_STAGING)
    } else {
        root.open_directory(POLICY_STAGING.as_ref())
    }.map_err(|_| PREFERENCE_UNAVAILABLE)?;
    #[cfg(windows)]
    {
        if !stages.same_new_file_security(&root).map_err(|_| PREFERENCE_UNAVAILABLE)? {
            return Err(PREFERENCE_UNAVAILABLE.into());
        }
        let mut file = stages.create_file(&name).map_err(|_| PREFERENCE_UNAVAILABLE)?;
        let created = file.snapshot().map_err(|_| PREFERENCE_UNAVAILABLE)?;
        if created.length != 0 || !root.matches_new_file_security(&file).map_err(|_| PREFERENCE_UNAVAILABLE)? {
            return Err(PREFERENCE_UNAVAILABLE.into());
        }
        #[cfg(test)]
        if let Some(length) = interrupt_after {
            file.write_range(0, &bytes[..length.min(bytes.len())]).map_err(|_| PREFERENCE_UNAVAILABLE)?;
            return Err(PREFERENCE_UNAVAILABLE.into());
        }
        file.write_range(0, &bytes).map_err(|_| PREFERENCE_UNAVAILABLE)?;
        drop(file);
        let mut sealed = stages.open_file(name.as_ref(), false).map_err(|_| PREFERENCE_UNAVAILABLE)?;
        let stamp = sealed.snapshot().map_err(|_| PREFERENCE_UNAVAILABLE)?;
        if stamp.identity != created.identity || stamp.creation_time != created.creation_time
            || stamp.length != bytes.len() as u64
            || !root.matches_new_file_security(&sealed).map_err(|_| PREFERENCE_UNAVAILABLE)?
            || sealed.read_range(stamp, 0, bytes.len() as u32).map_err(|_| PREFERENCE_UNAVAILABLE)? != bytes {
            return Err(PREFERENCE_UNAVAILABLE.into());
        }
    }
    #[cfg(not(windows))]
    {
        use std::io::Write;
        #[cfg(test)]
        let _ = interrupt_after;
        if create { fs::create_dir(&stage_root).map_err(|_| PREFERENCE_UNAVAILABLE)?; }
        tree::safe_directory(&stage_root).map_err(|_| PREFERENCE_UNAVAILABLE)?;
        let mut file = fs::OpenOptions::new().create_new(true).write(true).open(&staging).map_err(|_| PREFERENCE_UNAVAILABLE)?;
        file.write_all(&bytes).and_then(|()| file.sync_all()).map_err(|_| PREFERENCE_UNAVAILABLE)?;
    }
    crate::activation::require_no_pending(&data).map_err(|_| PREFERENCE_UNAVAILABLE)?;
    if read_record(&data)? != published { return Err(PREFERENCE_CHANGED.into()); }
    #[cfg(windows)]
    yichen_webview_native::durable_move(&staging, &target, true).map_err(|_| PREFERENCE_UNAVAILABLE)?;
    #[cfg(not(windows))]
    fs::rename(&staging, &target).map_err(|_| PREFERENCE_UNAVAILABLE)?;
    if read_record(&data)? != next { return Err(PREFERENCE_UNAVAILABLE.into()); }
    Ok(policy)
}

pub(crate) fn configure(builder: ClientBuilder, context: &ManagedContext) -> MaintenanceResult<ClientBuilder> {
    let policy = stored(context)?;
    let inherited = if policy.is_none() { environment_proxy() } else { None };
    if let Some(value) = inherited {
        let value = value.to_str().ok_or(PROXY_INVALID)?;
        let endpoint = parse_external_proxy(value)?;
        let bypass = std::env::var("NO_PROXY").or_else(|_| std::env::var("no_proxy")).unwrap_or_default();
        return Ok(with_proxy(builder, endpoint, Bypass::Environment(bypass)));
    }
    match policy.unwrap_or(NetworkPolicy::System { inherited: None }) {
        NetworkPolicy::Direct {} => Ok(builder.no_proxy()),
        NetworkPolicy::System { .. } => system_proxy(builder),
        NetworkPolicy::Manual { proxy_url } => Ok(with_proxy(builder, parse_proxy(&proxy_url, true)?, Bypass::None)),
    }
}

enum Bypass {
    None,
    #[cfg(any(windows, test))]
    Windows(String),
    Environment(String),
}

impl Bypass {
    fn matches(&self, target: &Url) -> bool {
        match self {
            Self::None => false,
            #[cfg(any(windows, test))]
            Self::Windows(rule) => windows_bypasses(rule, target),
            Self::Environment(rule) => environment_bypasses(rule, target),
        }
    }
}

fn with_proxy(builder: ClientBuilder, endpoint: Url, bypass: Bypass) -> ClientBuilder {
    // reqwest 0.12 does not apply its NoProxy matcher to custom routes.
    let proxy = Proxy::custom(move |target| {
        (release_origin(target) && !bypass.matches(target)).then(|| endpoint.clone())
    });
    builder.no_proxy().proxy(proxy)
}

const RELEASE_HOSTS: [&str; 4] = ["github.com", "api.github.com", "release-assets.githubusercontent.com", "objects.githubusercontent.com"];

fn release_origin(url: &Url) -> bool {
    url.scheme() == "https" && url.port_or_known_default() == Some(443)
        && url.username().is_empty() && url.password().is_none()
        && url.host_str().is_some_and(|host| RELEASE_HOSTS.contains(&host))
}

fn parse_proxy(input: &str, explicit_port: bool) -> MaintenanceResult<Url> {
    let (scheme, authority) = input.split_once("://").ok_or(PROXY_INVALID)?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    if !matches!(scheme, "http" | "https") || input.len() > 512 || authority.is_empty()
        || authority.bytes().any(|byte| !(0x21..=0x7e).contains(&byte) || matches!(byte, b'@' | b'/' | b'\\' | b'?' | b'#' | b'%')) {
        return Err(PROXY_INVALID.into());
    }
    let port = if let Some(rest) = authority.strip_prefix('[') {
        rest.split_once(']').and_then(|(_, tail)| tail.strip_prefix(':'))
    } else {
        authority.split_once(':').map(|(_, port)| port)
    };
    if explicit_port && port.is_none() || port.is_some_and(|port| {
        port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) || !port.parse::<u16>().is_ok_and(|port| port > 0)
    }) {
        return Err(PROXY_INVALID.into());
    }
    let url = Url::parse(input).map_err(|_| PROXY_INVALID)?;
    if !url.username().is_empty() || url.password().is_some() || url.path() != "/" || url.query().is_some()
        || url.fragment().is_some() || url.port_or_known_default() == Some(0) {
        return Err(PROXY_INVALID.into());
    }
    let host = url.host_str().ok_or(PROXY_INVALID)?;
    let admitted = if let Some(ipv6) = host.strip_prefix('[').and_then(|host| host.strip_suffix(']')) {
        ipv6.parse::<Ipv6Addr>().is_ok_and(|ip| !ip.is_unspecified() && !ip.is_multicast()
            && ip.to_ipv4_mapped().is_none_or(valid_proxy_ip))
    } else if let Ok(ip) = host.parse::<Ipv4Addr>() { valid_proxy_ip(ip) } else { valid_proxy_domain(host) };
    if !admitted { return Err(PROXY_INVALID.into()); }
    Ok(url)
}

fn valid_proxy_ip(ip: Ipv4Addr) -> bool { !ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast() }

fn valid_proxy_domain(domain: &str) -> bool {
    let domain = domain.strip_suffix('.').unwrap_or(domain);
    !RELEASE_HOSTS.contains(&domain) && !domain.ends_with(".localhost") && domain.len() <= 253
        && domain.split('.').all(|label| !label.is_empty() && label.len() <= 63
            && !label.starts_with('-') && !label.ends_with('-')
            && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
}

fn parse_external_proxy(value: &str) -> MaintenanceResult<Url> {
    if value.contains("://") { parse_proxy(value, false) } else { parse_proxy(&format!("http://{value}"), false) }
}

#[cfg(windows)]
fn system_proxy(builder: ClientBuilder) -> MaintenanceResult<ClientBuilder> {
    let settings = yichen_webview_native::system_proxy::read_current_user().map_err(|_| SYSTEM_PROXY_UNAVAILABLE)?;
    apply_windows_proxy(builder, settings)
}

#[cfg(windows)]
fn apply_windows_proxy(builder: ClientBuilder, settings: yichen_webview_native::system_proxy::SystemProxySettings)
    -> MaintenanceResult<ClientBuilder> {
    // No WPAD discovery or PAC execution. If there is no static HTTPS
    // route, automatic configuration is not an explicit direct connection.
    let endpoint = windows_https_proxy(settings.server.as_deref(), settings.auto_detect || settings.has_config_script)?;
    Ok(match endpoint {
        Some(endpoint) => with_proxy(builder, endpoint, settings.bypass.map_or(Bypass::None, Bypass::Windows)),
        None => builder.no_proxy(),
    })
}

#[cfg(not(windows))]
fn system_proxy(builder: ClientBuilder) -> MaintenanceResult<ClientBuilder> { Ok(builder.no_proxy()) }

#[cfg(any(windows, test))]
fn windows_https_proxy(server: Option<&str>, automatic: bool) -> MaintenanceResult<Option<Url>> {
    let Some(server) = server.map(str::trim).filter(|server| !server.is_empty()) else {
        return if automatic { Err(SYSTEM_PROXY_UNAVAILABLE.into()) } else { Ok(None) };
    };
    // Windows may supply one proxy for all schemes or a per-scheme list.
    let mut unqualified = None;
    let mut https = None;
    let mut other_scheme = false;
    let mut unsupported = false;
    for mapping in server.split(';').map(str::trim).filter(|mapping| !mapping.is_empty()) {
        let (slot, value) = match mapping.split_once('=') {
            Some((scheme, value)) if scheme.trim().eq_ignore_ascii_case("https") => (&mut https, value.trim()),
            Some((scheme, _)) if ["http", "ftp"].iter().any(|supported| scheme.trim().eq_ignore_ascii_case(supported)) => {
                other_scheme = true;
                continue;
            }
            Some(_) => { unsupported = true; continue; }
            None => (&mut unqualified, mapping),
        };
        if slot.replace(value).is_some() { return Err(SYSTEM_PROXY_UNAVAILABLE.into()); }
    }
    match https.or(unqualified) {
        Some(value) => parse_external_proxy(value).map(Some).map_err(|_| SYSTEM_PROXY_UNAVAILABLE.into()),
        None if other_scheme && !unsupported && !automatic => Ok(None),
        None => Err(SYSTEM_PROXY_UNAVAILABLE.into()),
    }
}

fn environment_bypasses(rules: &str, url: &Url) -> bool {
    let Some(host) = url.host_str() else { return false; };
    // Release origins are fixed DNS names; IP/CIDR bypass entries cannot apply to them.
    rules.split(',').map(str::trim).any(|rule| {
        let rule = rule.strip_prefix('.').unwrap_or(rule).to_ascii_lowercase();
        rule == "*" || host == rule || host.strip_suffix(&rule).is_some_and(|prefix| prefix.ends_with('.'))
    })
}

#[cfg(any(windows, test))]
fn windows_bypasses(rules: &str, url: &Url) -> bool {
    let Some(host) = url.host_str() else { return false; };
    rules.split(|c: char| c == ';' || c == ',' || c.is_ascii_whitespace()).any(|rule| {
        if rule.eq_ignore_ascii_case("<local>") { return !host.contains('.'); }
        let rule = rule.to_ascii_lowercase();
        let rule = if let Some((pattern, port)) = rule.rsplit_once(':') {
            if port.parse::<u16>().ok() != url.port_or_known_default() { return false; }
            pattern
        } else { &rule };
        !rule.is_empty() && host_matches(rule, host)
    })
}

#[cfg(any(windows, test))]
fn host_matches(rule: &str, mut host: &str) -> bool {
    let Some((start, rest)) = rule.split_once('*') else { return rule == host; };
    let Some(without_start) = host.strip_prefix(start) else { return false; };
    let mut fragments = rest.split('*').peekable();
    host = without_start;
    while let Some(fragment) = fragments.next() {
        if fragments.peek().is_none() { return host.ends_with(fragment); }
        let Some(index) = host.find(fragment) else { return false; };
        host = &host[index + fragment.len()..];
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manual(value: &str) -> NetworkPolicy { NetworkPolicy::Manual { proxy_url: value.to_owned() } }

    #[cfg(windows)]
    struct Fixture { _directory: tempfile::TempDir, context: ManagedContext }

    #[cfg(windows)]
    impl Fixture {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let installation = directory.path().join("installation");
            fs::create_dir(&installation).unwrap();
            let manifest = serde_json::json!({
                "schema_version":2,"product":"\u{6613}\u{8fb0}","version":"0.3.0","platform":"windows-x86_64",
                "executable":"yichen.exe","data_directory":"data","distribution":"portable-test-candidate",
                "build_id":"a".repeat(64),"program_files":[{"path":"yichen.exe","size_bytes":1,"sha256":"b".repeat(64)}]
            });
            tree::write_json(&installation.join(crate::manifest::RELEASE_MANIFEST), &manifest).unwrap();
            let context = ManagedContext::open(&installation).unwrap();
            Self { _directory: directory, context }
        }
    }

    #[test]
    fn manual_proxy_accepts_only_a_credential_free_http_origin_with_explicit_port() {
        for (entered, canonical) in [
            ("http://127.0.0.1:7890", "http://127.0.0.1:7890"),
            ("http://[::1]:7890", "http://[::1]:7890"),
            ("https://Proxy.Example:443/", "https://proxy.example:443"),
            ("http://LAN-Proxy:80", "http://lan-proxy:80"),
        ] {
            assert!(manual(entered).normalize(false).unwrap() == manual(canonical));
            assert!(manual(canonical).normalize(false).unwrap() == manual(canonical));
        }
        for value in ["http://localhost", "http://localhost:", "http://localhost:0", "http://localhost:+80",
            "http://localhost:65536", "http://user:pw@localhost:7890", "http://@localhost:7890",
            "http://localhost:7890/?secret", "http://localhost:7890#secret", "http://localhost:7890/private/..",
            "http://localhost:7890//", "http://localhost:7890\\", "socks5://localhost:1080",
            "http://yichen-attachment.localhost:80", "https://github.com.:443", "http://[::]:80", "http://0.0.0.0:80"] {
            assert_eq!(manual(value).normalize(false).err().as_deref(), Some(PROXY_INVALID), "{value}");
        }
    }

    #[test]
    fn an_unset_launch_is_never_a_saved_system_choice_or_a_valid_write() {
        let explicit = NetworkPolicy::System { inherited: None };
        assert_eq!(serde_json::to_value(&explicit).unwrap(), serde_json::json!({"mode":"system"}));
        assert!(effective_policy(None) != explicit);
        for inherited in [false, true] {
            let expected: NetworkPolicy = serde_json::from_value(serde_json::json!({"mode":"system","inherited":inherited})).unwrap();
            assert!(expected != explicit);
            assert!(expected.clone().normalize(true).unwrap() == expected);
            assert_eq!(expected.normalize(false).err().as_deref(), Some(PROXY_INVALID));
        }
    }

    #[cfg(windows)]
    #[test]
    fn system_proxy_never_silently_bypasses_automatic_configuration() {
        use yichen_webview_native::system_proxy::SystemProxySettings;
        let route = |auto_detect, has_config_script, server: Option<&str>| {
            apply_windows_proxy(reqwest::blocking::Client::builder(), SystemProxySettings {
                auto_detect, has_config_script, server: server.map(str::to_owned), bypass: None,
            })
        };
        for (detect, script) in [(true, false), (false, true), (true, true)] {
            for server in [None, Some(" "), Some("http=127.0.0.1:8080")] {
                assert_eq!(route(detect, script, server).err().as_deref(), Some(SYSTEM_PROXY_UNAVAILABLE));
            }
            assert!(route(detect, script, Some("https=127.0.0.1:7890")).is_ok());
        }
        assert!(route(false, false, None).is_ok());
    }

    #[test]
    fn system_proxy_uses_https_mapping_and_no_proxy_rules_only_for_release_origins() {
        let proxy = windows_https_proxy(Some("http=other:1111; HTTPS=127.0.0.1:7890; socks=other:1080"), false).unwrap().unwrap();
        assert_eq!(proxy.as_str(), "http://127.0.0.1:7890/");
        assert_eq!(windows_https_proxy(Some("proxy.example:80"), false).unwrap().unwrap().as_str(), "http://proxy.example/");
        assert!(windows_https_proxy(None, false).unwrap().is_none());
        for (server, script) in [(None, true), (Some("https=socks5://localhost:1080"), false),
            (Some("https=secret@localhost:7890"), false), (Some("https=one;https=two"), false)] {
            assert_eq!(windows_https_proxy(server, script).unwrap_err(), SYSTEM_PROXY_UNAVAILABLE);
        }
        let asset = Url::parse("https://release-assets.githubusercontent.com/release.bin").unwrap();
        let api = Url::parse("https://api.github.com/repos/example/releases").unwrap();
        assert!(release_origin(&asset) && release_origin(&api));
        assert!(Bypass::Windows("<local>;*.githubusercontent.com:443".into()).matches(&asset));
        assert!(!Bypass::Windows("<local>;*.githubusercontent.com:80".into()).matches(&asset));
        assert!(!Bypass::Windows("<local>;*.githubusercontent.com".into()).matches(&api));
        assert!(Bypass::Environment("127.0.0.1, .github.com".into()).matches(&api));
        assert!(!Bypass::Environment("127.0.0.1, github.com".into()).matches(&asset));
        for url in ["https://localhost", "https://127.0.0.1/control", "https://10.0.0.7/control",
            "https://api.github.com.example", "https://github.com:8443", "http://github.com"] {
            assert!(!release_origin(&Url::parse(url).unwrap()), "{url}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn saving_the_default_route_pins_system_and_invalidates_unsaved_edits() {
        let fixture = Fixture::new();
        let context = &fixture.context;
        let initial = get(context).unwrap();
        assert!(matches!(&initial, NetworkPolicy::System { inherited: Some(_) }));
        let writer = DataWriterLease::acquire(&context.data_root).unwrap();
        let explicit = NetworkPolicy::System { inherited: None };
        assert!(set(context, &writer, initial.clone(), explicit.clone()).unwrap() == explicit);
        assert_eq!(set(context, &writer, initial, NetworkPolicy::Direct {}).err().as_deref(), Some(PREFERENCE_CHANGED));
        assert!(get(context).unwrap() == explicit);
        assert!(stored(context).unwrap() == Some(explicit));
    }

    #[cfg(windows)]
    #[test]
    fn policy_round_trips_under_a_protected_data_root_without_auto_propagation() {
        let fixture = Fixture::new();
        let context = &fixture.context;
        let data = tree::create_private_copy_target(&context.data_root).unwrap();
        data.verify_for_inheritance().unwrap();
        let writer = DataWriterLease::acquire(&context.data_root).unwrap();
        let saved = set(context, &writer, get(context).unwrap(), NetworkPolicy::Direct {}).unwrap();
        assert!(matches!(saved, NetworkPolicy::Direct {}));
        let reopened = ManagedContext::open(&context.installation_root).unwrap();
        assert!(get(&reopened).unwrap() == saved);
        data.verify().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn policy_is_read_only_until_saved_and_compare_and_set_is_installation_bound() {
        let fixture = Fixture::new();
        let context = &fixture.context;
        let other_installation = Fixture::new();
        let initial = get(context).unwrap();
        assert!(matches!(&initial, NetworkPolicy::System { .. }));
        assert!(!context.data_root.exists());
        let writer = DataWriterLease::acquire(&context.data_root).unwrap();
        let other_writer = DataWriterLease::acquire(&other_installation.context.data_root).unwrap();
        let user_note = context.data_root.join("user-note.txt");
        fs::write(&user_note, b"untouched").unwrap();
        assert_eq!(set(context, &other_writer, initial.clone(), NetworkPolicy::Direct {}).err().as_deref(), Some(PREFERENCE_UNAVAILABLE));
        assert!(DataWriterLease::acquire(&context.data_root).is_err());
        let saved = set(context, &writer, initial.clone(), manual("https://Proxy.Example:443/")).unwrap();
        assert!(saved == manual("https://proxy.example:443"));
        let independent = ManagedContext::open(&context.installation_root).unwrap();
        assert!(get(&independent).unwrap() == saved);
        assert_eq!(set(context, &writer, initial, NetworkPolicy::Direct {}).err().as_deref(), Some(PREFERENCE_CHANGED));
        assert!(matches!(get(&other_installation.context).unwrap(), NetworkPolicy::System { .. }));

        // Two installations may use the same external Data at different times.
        let mut shared_data = other_installation.context.clone();
        shared_data.data_root = context.data_root.clone();
        let other_initial = get(&shared_data).unwrap();
        assert!(matches!(&other_initial, NetworkPolicy::System { .. }));
        set(&shared_data, &writer, other_initial, manual("http://127.0.0.1:7890")).unwrap();
        assert!(get(&independent).unwrap() == saved);

        let mut interrupted = read_record(&context.data_root).unwrap();
        let binding = crate::installation_digest(&context.installation_root);
        let staging = context.data_root.join(POLICY_STAGING).join(stage_name(&binding, "already-written"));
        interrupted.writer_installation = binding.clone();
        interrupted.installations.insert(binding, manual("https://abandoned.example:443"));
        fs::write(&staging, encode_record(&interrupted).unwrap()).unwrap();
        assert!(get(&independent).unwrap() == saved);
        assert!(matches!(set(context, &writer, saved, NetworkPolicy::Direct {}).unwrap(), NetworkPolicy::Direct {}));
        assert_eq!(fs::read(&staging).unwrap(), encode_record(&interrupted).unwrap());
        assert!(matches!(get(&independent).unwrap(), NetworkPolicy::Direct {}));
        assert!(get(&shared_data).unwrap() == manual("http://127.0.0.1:7890"));
        assert!(!context.state_root.exists());
        assert_eq!(fs::read(user_note).unwrap(), b"untouched");
    }

    #[cfg(windows)]
    #[test]
    fn torn_preference_does_not_block_a_new_save_or_damage_the_other_installation() {
        let fixture = Fixture::new();
        let context = &fixture.context;
        let other = Fixture::new();
        let mut shared = other.context.clone();
        shared.data_root = context.data_root.clone();
        let writer = DataWriterLease::acquire(&context.data_root).unwrap();
        let saved = set(context, &writer, get(context).unwrap(), manual("https://original.example:443")).unwrap();
        let other_saved = set(&shared, &writer, get(&shared).unwrap(), manual("http://127.0.0.1:7890")).unwrap();
        let preference = context.data_root.join(POLICY_FILE);
        let original = fs::read(&preference).unwrap();
        let torn = preference.with_extension("next.json");
        fs::write(&torn, b"{").unwrap();
        let mut retained = Vec::new();
        for (attempt, length) in [("empty", 0), ("torn", 1), ("flushed", usize::MAX)] {
            assert!(save_attempt(context, &writer, saved.clone(), manual("https://uncommitted.example:443"),
                attempt, Some(length)).is_err());
            let path = context.data_root.join(POLICY_STAGING).join(stage_name(&crate::installation_digest(&context.installation_root), attempt));
            let bytes = fs::read(&path).unwrap();
            if length == usize::MAX { assert!(decode_record(&bytes).is_ok()); } else { assert_eq!(bytes.len(), length); }
            retained.push((path, bytes));
        }
        drop(writer);

        let cold = ManagedContext::open(&context.installation_root).unwrap();
        let writer = DataWriterLease::acquire(&cold.data_root).unwrap();
        assert!(get(&cold).unwrap() == saved);
        assert_eq!(fs::read(&preference).unwrap(), original);
        assert!(set(&cold, &writer, saved.clone(), NetworkPolicy::Direct {}).is_ok(),
            "a previous interrupted write cannot deny a new explicit choice");
        assert!(matches!(get(&cold).unwrap(), NetworkPolicy::Direct {}));
        assert_eq!(set(&cold, &writer, saved, NetworkPolicy::System { inherited: None }).err().as_deref(),
            Some(PREFERENCE_CHANGED));
        assert!(get(&shared).unwrap() == other_saved);
        assert_eq!(fs::read(&torn).unwrap(), b"{");
        for (path, bytes) in retained { assert_eq!(fs::read(path).unwrap(), bytes); }
    }

    #[cfg(windows)]
    #[test]
    fn unknown_staging_is_not_activated_or_replaced() {
        let fixture = Fixture::new();
        let context = &fixture.context;
        let writer = DataWriterLease::acquire(&context.data_root).unwrap();
        let other = Fixture::new();
        let mut shared_data = other.context.clone();
        shared_data.data_root = context.data_root.clone();
        let saved = set(context, &writer, get(context).unwrap(), NetworkPolicy::Direct {}).unwrap();
        let other_saved = set(&shared_data, &writer, get(&shared_data).unwrap(), manual("http://127.0.0.1:7890")).unwrap();
        let preference = context.data_root.join(POLICY_FILE);
        let staging = context.data_root.join(POLICY_STAGING).join(stage_name(&crate::installation_digest(&context.installation_root), "collision"));
        let published_bytes = fs::read(&preference).unwrap();
        let other_binding = crate::installation_digest(&shared_data.installation_root);

        let mut candidate = read_record(&context.data_root).unwrap();
        assert!(candidate.writer_installation == other_binding);
        let other_writer_bytes = encode_record(&candidate).unwrap();
        let binding = crate::installation_digest(&context.installation_root);
        candidate.writer_installation = binding.clone();
        candidate.installations.insert(binding, manual("https://pending.example:443"));
        let complete = encode_record(&candidate).unwrap();
        let noncanonical = serde_json::to_vec_pretty(&candidate).unwrap();
        let mut wrong_schema = candidate.clone();
        wrong_schema.schema_version = 2;
        candidate.installations.remove(&other_binding);
        let missing_other_record = encode_record(&candidate).unwrap();
        candidate.installations.insert(other_binding, NetworkPolicy::Direct {});
        let changed_other_record = encode_record(&candidate).unwrap();

        for unowned in [b"unrelated content".to_vec(), complete[..complete.len() - 1].to_vec(),
            noncanonical, encode_record(&wrong_schema).unwrap(), other_writer_bytes,
            missing_other_record, changed_other_record] {
            fs::write(&staging, &unowned).unwrap();
            assert_eq!(save_attempt(context, &writer, saved.clone(), manual("http://127.0.0.1:8080"), "collision", None)
                .err().as_deref(), Some(PREFERENCE_UNAVAILABLE));
            assert_eq!(fs::read(&staging).unwrap(), unowned);
            assert_eq!(fs::read(&preference).unwrap(), published_bytes);
            assert!(get(context).unwrap() == saved);
            assert!(get(&shared_data).unwrap() == other_saved);
        }
    }

    #[cfg(windows)]
    #[test]
    fn data_preference_will_not_follow_hard_links_or_write_during_recovery() {
        let fixture = Fixture::new();
        let context = &fixture.context;
        let writer = DataWriterLease::acquire(&context.data_root).unwrap();
        let current = get(context).unwrap();
        let pending = context.data_root.join(crate::PENDING_FILE);
        fs::write(&pending, b"pending fixture").unwrap();
        assert_eq!(set(context, &writer, current.clone(), NetworkPolicy::Direct {}).err().as_deref(), Some(PREFERENCE_UNAVAILABLE));
        let preference = context.data_root.join(POLICY_FILE);
        assert!(!preference.exists());
        fs::remove_file(pending).unwrap();
        let unrelated = context.data_root.join("unrelated-note.txt");
        fs::write(&unrelated, b"untouched").unwrap();
        fs::hard_link(&unrelated, &preference).unwrap();
        assert_eq!(get(context).err().as_deref(), Some(PREFERENCE_UNAVAILABLE));
        assert_eq!(set(context, &writer, current.clone(), NetworkPolicy::Direct {}).err().as_deref(), Some(PREFERENCE_UNAVAILABLE));
        assert_eq!(fs::read(unrelated).unwrap(), b"untouched");

        fs::remove_file(&preference).unwrap();
        let binding = crate::installation_digest(&context.installation_root);
        let candidate = PolicyRecord { schema_version: 1, writer_installation: binding.clone(),
            installations: BTreeMap::from([(binding, NetworkPolicy::Direct {})]) };
        let bytes = encode_record(&candidate).unwrap();
        let user_file = context.data_root.join("unrelated-shadow.json");
        fs::create_dir(context.data_root.join(POLICY_STAGING)).unwrap();
        let staging = context.data_root.join(POLICY_STAGING).join(stage_name(&candidate.writer_installation, "linked"));
        fs::write(&user_file, &bytes).unwrap();
        fs::hard_link(&user_file, &staging).unwrap();
        assert_eq!(save_attempt(context, &writer, current.clone(), NetworkPolicy::Direct {}, "linked", None)
            .err().as_deref(), Some(PREFERENCE_UNAVAILABLE));
        assert_eq!(fs::read(&staging).unwrap(), bytes);
        assert_eq!(fs::read(&user_file).unwrap(), bytes);
        assert!(!preference.exists());
        assert!(get(context).unwrap() == current);
    }

    #[cfg(windows)]
    #[test]
    fn release_client_uses_the_stored_proxy_without_exposing_credentials_or_falling_back() {
        use std::{io::{Read, Write}, net::TcpListener, thread, time::{Duration, Instant}};
        use crate::managed::download;

        let fixture = Fixture::new();
        let direct = TcpListener::bind("127.0.0.1:0").unwrap();
        direct.set_nonblocking(true).unwrap();
        let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
        proxy.set_nonblocking(true).unwrap();
        let writer = DataWriterLease::acquire(&fixture.context.data_root).unwrap();
        set(&fixture.context, &writer, get(&fixture.context).unwrap(), manual(&format!("http://{}", proxy.local_addr().unwrap()))).unwrap();
        let independent = ManagedContext::open(&fixture.context.installation_root).unwrap();
        // Both endpoints are local, even if routing regresses. Reject CONNECT to test fail-closed behavior.
        let client = configure(download::client_builder(), &independent).unwrap()
            .resolve("github.com", direct.local_addr().unwrap())
            .connect_timeout(Duration::from_secs(2)).timeout(Duration::from_secs(2)).build().unwrap();
        let server = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(3);
            let (mut socket, _) = loop {
                match proxy.accept() {
                    Ok(accepted) => break accepted,
                    Err(error) if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
                    Err(error) => panic!("proxy accept failed: {error}"),
                }
            };
            // Windows can inherit the non-blocking mode of the listener.
            socket.set_nonblocking(false).unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            socket.set_write_timeout(Some(Duration::from_secs(1))).unwrap();
            let mut request = Vec::new();
            while request.len() < 4096 && !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                socket.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            socket.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n").unwrap();
            String::from_utf8(request).unwrap()
        });
        let reply = client.get("https://github.com/release-fixture?synthetic-query=inside-tls")
            .bearer_auth("synthetic-token").send();
        let connect = server.join().unwrap().to_ascii_lowercase();
        assert!(reply.is_err());
        assert!(connect.starts_with("connect github.com:443 http/1.1\r\n"));
        for hidden in ["synthetic-token", "synthetic-query", "authorization", "release-fixture"] {
            assert!(!connect.contains(hidden));
        }
        assert!(matches!(direct.accept(), Err(error) if error.kind() == ErrorKind::WouldBlock));
    }
}
