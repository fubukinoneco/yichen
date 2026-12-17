//! Local main-renderer composer only. The framework receives the session reference,
//! never the private record. SQLite holds ciphertext; the OS key store holds its key.
use std::path::Path;

use crate::{DesktopIdentityState, DesktopLlmWorkbenchState, conversation_workbench::LocalSessionPin};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager, Webview};
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope};
use yichen_identity::{
    ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreErrorKind, SecretBytes,
};
use yichen_platform_windows::WindowsProtectedSecretStore;

const INVALID: &str = "desktop.private_composer_invalid";
const DENIED: &str = "desktop.private_composer_denied";
const FAILED: &str = "desktop.private_composer_unavailable";
const CONFLICT: &str = "desktop.private_composer_conflict";
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    person: String,
    workspace: String,
    project: String,
    conversation: String,
    owner_epoch: u64,
    #[serde(default)]
    design: bool,
    action: Action,
}
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Read,
    Replace {
        login: String,
        expected: Option<String>,
        record: Option<String>,
    },
}

fn id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Request {
    fn pin(&self) -> LocalSessionPin<'_> {
        LocalSessionPin {
            workspace: &self.workspace,
            project: &self.project,
            conversation: &self.conversation,
            owner_epoch: self.owner_epoch,
            design: self.design,
        }
    }
}

fn admitted(page: &Value, r: &Request) -> bool {
    r.pin().verified(page).is_some_and(|row| row["capabilities"]["send"] == true)
}

fn cipher(
    store: &dyn ProtectedSecretStore,
    reference: &ProtectedSecretRef,
    create: bool,
) -> Result<XChaCha20Poly1305, &'static str> {
    let key = match store.load(reference) {
        Ok(key) => key,
        Err(e) if create && e.kind() == ProtectedSecretStoreErrorKind::NotFound => {
            let mut bytes = vec![0; 32];
            getrandom::fill(&mut bytes).map_err(|_| FAILED)?;
            let key = SecretBytes::from_bytes(bytes).map_err(|_| FAILED)?;
            store.store_new(reference, &key).map_err(|_| FAILED)?;
            key
        }
        Err(_) => return Err(FAILED),
    };
    XChaCha20Poly1305::new_from_slice(key.expose()).map_err(|_| FAILED)
}

#[tauri::command]
pub(crate) async fn desktop_private_composer(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<Request>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    crate::conversation_desktop_targets::dispatch(app, caller, request, "desktop.private_composer", |app, _, scope, trace, r| {
        if r.person != scope.native.owner_person_id || r.workspace != scope.native.personal_workspace_id { return Err(DENIED); }
        if !id(&r.project) || !id(&r.conversation) { return Err(INVALID); }
        let stamp = hex::encode(Sha256::digest(serde_json::to_vec(&("private-composer-login-v1",
            &scope.epoch, &r.person, &r.workspace, &r.project, &r.conversation, r.owner_epoch)).map_err(|_| INVALID)?));
        if let Action::Replace {login, expected, record} = &r.action {
            if login != &stamp { return Err(DENIED); }
            if expected.as_deref().is_some_and(|v| !id(v)) || record.as_ref().is_some_and(|v| v.len() > 256 * 1024) { return Err(INVALID); }
        }
        let wb = app.state::<DesktopLlmWorkbenchState>();
        wb.ensure_person_active(&r.person)?;
        let (operation, target) = r.pin().lookup();
        let page = wb.native_conversation_request(&r.person, trace,
            crate::conversation_workbench::identity_payload(scope, operation, target))?;
        if !admitted(&page, &r) { return Err(DENIED); }
        let identity = app.state::<DesktopIdentityState>();
        identity.check_interconnect_scope(scope)?;
        let path = scope.profile.paths().identity_directory().join("private-composer-v1.sqlite3");
        let Some(db) = open_store(&path, &r.action)? else {
            return Ok(json!({"login":stamp,"revision":null,"record":null}));
        };
        let key_owner = serde_json::to_vec(&("private-composer-v1",&r.person,&r.workspace,&scope.native.device_id)).map_err(|_| FAILED)?;
        let key_ref = ProtectedSecretRef::new(format!("composer.{}",hex::encode(Sha256::digest(key_owner)))).map_err(|_| INVALID)?;
        let slot = hex::encode(Sha256::digest(serde_json::to_vec(&(key_ref.as_str(), &r.project, &r.conversation, r.owner_epoch)).map_err(|_| FAILED)?));
        access(db, r.action, &stamp, &key_ref, &slot, &WindowsProtectedSecretStore::new(), || identity.enter_interconnect_commit(scope))
    }).await
}

fn open_store(path: &Path, action: &Action) -> Result<Option<Connection>, &'static str> {
    let flags = if matches!(action, Action::Read) {
        match std::fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(FAILED),
            Ok(_) => OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        }
    } else {
        OpenFlags::default()
    };
    Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)
        .map(Some)
        .map_err(|_| FAILED)
}

fn access<G>(
    mut db: Connection,
    action: Action,
    login: &str,
    key_ref: &ProtectedSecretRef,
    slot: &str,
    store: &dyn ProtectedSecretStore,
    admit_commit: impl FnOnce() -> Result<G, &'static str>,
) -> Result<Value, &'static str> {
    db.busy_timeout(std::time::Duration::from_secs(2))
        .map_err(|_| FAILED)?;
    let read_only = matches!(action, Action::Read);
    if !read_only {
        db.execute_batch("PRAGMA secure_delete=ON; CREATE TABLE IF NOT EXISTS drafts(slot TEXT PRIMARY KEY, revision TEXT NOT NULL, nonce BLOB NOT NULL, body BLOB NOT NULL);
            CREATE TABLE IF NOT EXISTS cleared(slot TEXT PRIMARY KEY, revision TEXT NOT NULL)").map_err(|_| FAILED)?;
    }
    let tx = db
        .transaction_with_behavior(if read_only { TransactionBehavior::Deferred } else { TransactionBehavior::Immediate })
        .map_err(|_| FAILED)?;
    let previous: Option<(String, Vec<u8>, Vec<u8>)> = tx
        .query_row(
            "SELECT revision,nonce,body FROM drafts WHERE slot=?1",
            [&slot],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(|_| FAILED)?;
    // Deleting a body must not let a delayed writer with an older empty-slot
    // snapshot recreate it. Only a random compare token survives a clear.
    let cleared: Option<String> = if previous.is_none() {
        tx.query_row(
            "SELECT revision FROM cleared WHERE slot=?1",
            [slot],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| FAILED)?
    } else {
        None
    };
    match action {
        Action::Read => {
            let Some((revision, nonce, body)) = previous else {
                return Ok(json!({"login":login,"revision":cleared,"record":null}));
            };
            if nonce.len() != 24 {
                return Err(FAILED);
            }
            let aad = format!("{slot}:{revision}");
            let plain = cipher(store, key_ref, false)?
                .decrypt(
                    XNonce::from_slice(&nonce),
                    Payload {
                        msg: &body,
                        aad: aad.as_bytes(),
                    },
                )
                .map_err(|_| FAILED)?;
            let record = String::from_utf8(plain).map_err(|_| FAILED)?;
            Ok(json!({"login":login,"revision":revision,"record":record}))
        }
        Action::Replace {
            expected, record, ..
        } => {
            if previous.as_ref().map(|p| &p.0).or(cleared.as_ref()) != expected.as_ref() {
                return Err(CONFLICT);
            }
            let revision = if let Some(record) = record {
                let revision = crate::ipc::random_hex(16)?;
                let mut nonce = [0; 24];
                getrandom::fill(&mut nonce).map_err(|_| FAILED)?;
                let aad = format!("{slot}:{revision}");
                let empty_store: bool = tx
                    .query_row("SELECT NOT EXISTS(SELECT 1 FROM drafts)", [], |row| {
                        row.get(0)
                    })
                    .map_err(|_| FAILED)?;
                let body = cipher(store, key_ref, empty_store)?
                    .encrypt(
                        XNonce::from_slice(&nonce),
                        Payload {
                            msg: record.as_bytes(),
                            aad: aad.as_bytes(),
                        },
                    )
                    .map_err(|_| FAILED)?;
                tx.execute(
                    "INSERT OR REPLACE INTO drafts VALUES (?1,?2,?3,?4)",
                    params![slot, revision, nonce, body],
                )
                .map_err(|_| FAILED)?;
                tx.execute("DELETE FROM cleared WHERE slot=?1", [slot])
                    .map_err(|_| FAILED)?;
                Some(revision)
            } else {
                tx.execute("DELETE FROM drafts WHERE slot=?1", [&slot])
                    .map_err(|_| FAILED)?;
                let revision = crate::ipc::random_hex(16)?;
                tx.execute(
                    "INSERT OR REPLACE INTO cleared VALUES (?1,?2)",
                    params![slot, revision],
                )
                .map_err(|_| FAILED)?;
                Some(revision)
            };
            let _guard = admit_commit()?;
            tx.commit().map_err(|_| FAILED)?;
            Ok(json!({"revision":revision}))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_identity::ProtectedSecretStoreError;
    struct TestKey;
    impl ProtectedSecretStore for TestKey {
        fn load(&self, _: &ProtectedSecretRef) -> Result<SecretBytes, ProtectedSecretStoreError> {
            Ok(SecretBytes::from_bytes(vec![71; 32]).unwrap())
        }
        fn store_new(
            &self,
            _: &ProtectedSecretRef,
            _: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            unreachable!()
        }
        fn delete(&self, _: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            unreachable!()
        }
    }
    #[test]
    fn reading_drafts_neither_creates_nor_initializes_an_unrelated_database() {
        let path = std::env::temp_dir().join(format!("private-composer-{}.sqlite", crate::ipc::random_hex(16).unwrap()));
        assert!(open_store(&path, &Action::Read).unwrap().is_none());
        assert!(!path.exists());
        Connection::open(&path).unwrap().execute_batch("CREATE TABLE unrelated(value TEXT)").unwrap();
        let before = std::fs::read(&path).unwrap();
        let db = open_store(&path, &Action::Read).unwrap().unwrap();
        assert!(db.is_readonly(rusqlite::DatabaseName::Main).unwrap());
        assert_eq!(access(db, Action::Read, "login", &ProtectedSecretRef::new("composer.test").unwrap(), "A", &TestKey,
            || -> Result<(), &'static str> { panic!("read cannot commit") }), Err(FAILED));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn design_drafts_bind_the_exact_design_and_never_use_the_public_sidebar() {
        let request = Request {
            person: "owner".into(),
            workspace: "w".into(),
            project: "p".into(),
            conversation: "c".into(),
            owner_epoch: 2,
            design: true,
            action: Action::Read,
        };
        let (operation, query) = request.pin().lookup();
        assert_eq!(operation, "conversation.framework.design.session");
        assert_eq!(query, json!({"project_id":"p","conversation_id":"c","owner_epoch":2}));
        let row = json!({
            "logical_project":true, "target":{"kind":"workbench"}, "state":"open",
            "capabilities":{"send":true}, "session":{"authority":"workbench","source_workspace_id":"w",
                "conversation_id":"c"}, "project_id":"p", "owner_epoch":2
        });
        assert!(admitted(&row, &request));
        assert!(!admitted(&json!({"workspace_id":"w","pinned":[row]}), &request));
        for (path, value) in [
            ("/logical_project", json!(false)),
            ("/session/source_workspace_id", json!("elsewhere")),
            ("/session/authority", json!("beichen")),
            ("/project_id", json!("other")),
            ("/session/conversation_id", json!("other")),
            ("/owner_epoch", json!(3)),
            ("/capabilities/send", json!(false)),
            ("/state", json!("closed")),
        ] {
            let mut denied = row.clone();
            *denied.pointer_mut(path).unwrap() = value;
            assert!(!admitted(&denied, &request));
        }
        let ordinary = Request { design: false, ..request };
        assert_eq!(ordinary.pin().lookup().0, "conversation.framework.session.sidebar");
        assert!(!admitted(&row, &ordinary));
    }

    #[test]
    fn cold_ciphertext_revision_revoke_and_scoped_delete() {
        let scope = Request {
            person: "self".into(),
            workspace: "w".into(),
            project: "p".into(),
            conversation: "c".into(),
            owner_epoch: 4,
            design: false,
            action: Action::Read,
        };
        let allowed = json!({"workspace_id":"w", "pinned":[{"state":"open","capabilities":{"send":true},
            "session":{"authority":"workbench","source_workspace_id":"w","conversation_id":"c"},
            "project_id":"p","owner_epoch":4}]});
        assert!(admitted(&allowed, &scope));
        for (path, value) in [
            ("/workspace_id", json!("other")),
            ("/pinned/0/project_id", json!("other")),
            ("/pinned/0/session/conversation_id", json!("other")),
            ("/pinned/0/owner_epoch", json!(5)),
            ("/pinned/0/capabilities/send", json!(false)),
            ("/pinned/0/state", json!("closed")),
        ] {
            let mut denied = allowed.clone();
            *denied.pointer_mut(path).unwrap() = value;
            assert!(!admitted(&denied, &scope));
        }
        let path = std::env::temp_dir().join(format!(
            "private-composer-{}.sqlite",
            crate::ipc::random_hex(16).unwrap()
        ));
        let reference = ProtectedSecretRef::new("composer.test").unwrap();
        let run = |slot, action, allowed| {
            access(
                open_store(&path, &action).unwrap().unwrap(),
                action,
                "login",
                &reference,
                slot,
                &TestKey,
                || if allowed { Ok(()) } else { Err(DENIED) },
            )
        };
        let edit = |rev: Option<&str>, text: Option<&str>| Action::Replace {
            login: "login".into(),
            expected: rev.map(str::to_owned),
            record: text.map(str::to_owned),
        };
        let body = "private-text-not-in-the-db";
        let receipt = run("A", edit(None, Some(body)), true).unwrap();
        let rev = receipt["revision"].as_str();
        assert!(rev.is_some());
        assert!(
            !std::fs::read(&path)
                .unwrap()
                .windows(body.len())
                .any(|s| s == body.as_bytes())
        );
        assert_eq!(run("A", Action::Read, true).unwrap()["record"], body);
        assert!(run("B", Action::Read, true).unwrap()["record"].is_null());
        run("B", edit(None, Some("other")), true).unwrap();
        assert_eq!(run("A", edit(None, None), true), Err(CONFLICT));
        assert_eq!(run("A", edit(rev, None), false), Err(DENIED));
        assert_eq!(run("A", Action::Read, true).unwrap()["record"], body);
        run("A", edit(rev, None), true).unwrap();
        assert!(run("A", Action::Read, true).unwrap()["record"].is_null());
        assert_eq!(run("A", edit(None, Some("obsolete")), true), Err(CONFLICT));
        assert_eq!(run("B", Action::Read, true).unwrap()["record"], "other");
        std::fs::remove_file(path).unwrap();
    }
}
