//! Host-only handoff offers. The offer never conveys a model lease or a URL to the renderer.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::Url;
use yichen_contracts::BrowserServiceOperationCorrelationRef;

use super::conversation_scope::ConversationBrowserScope;
use super::network::destination_resolution_target;
use crate::ipc;

const TTL: Duration = Duration::from_secs(300);
const MAX_OFFERS: usize = 128;
const MAX_PER_CONVERSATION: usize = 5;
const UNAVAILABLE: &str = "browser_service.conversation_offer_unavailable";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct PageOffer {
    pub id: String,
    pub origin: String,
}

struct PendingOffer {
    scope: ConversationBrowserScope,
    request: BrowserServiceOperationCorrelationRef,
    page: PageOffer,
    url: Option<Url>,
    expires: Instant,
}

#[derive(Default)]
pub(super) struct ConversationPageOffers {
    pending: Mutex<BTreeMap<String, PendingOffer>>,
}

impl ConversationPageOffers {
    pub(super) fn publish(
        &self,
        scope: &ConversationBrowserScope,
        request: &BrowserServiceOperationCorrelationRef,
        url: Url,
        now: Instant,
    ) -> Result<PageOffer, &'static str> {
        // This only admits a syntactically eligible public destination. The future user
        // open must resolve it again through BrowserService before a load can start.
        destination_resolution_target(url.as_str()).map_err(|_| UNAVAILABLE)?;
        let mut pending = self.pending.lock().map_err(|_| UNAVAILABLE)?;
        pending.retain(|_, offer| offer.expires > now);
        if let Some(offer) = pending.values().find(|offer| &offer.scope == scope && &offer.request == request) {
            return if offer.url.as_ref() == Some(&url) { Ok(offer.page.clone()) } else { Err(UNAVAILABLE) };
        }
        if pending.len() >= MAX_OFFERS
            || pending.values().filter(|offer| &offer.scope == scope).count() >= MAX_PER_CONVERSATION
        {
            return Err(UNAVAILABLE);
        }
        let id = ipc::random_hex(16)?;
        if pending.contains_key(&id) {
            return Err(UNAVAILABLE);
        }
        let page = PageOffer { id: id.clone(), origin: url.origin().ascii_serialization() };
        pending.insert(id, PendingOffer {
            scope: scope.clone(), request: request.clone(), page: page.clone(), url: Some(url), expires: now + TTL,
        });
        Ok(page)
    }

    pub(super) fn list(&self, scope: &ConversationBrowserScope, now: Instant) -> Result<Vec<PageOffer>, &'static str> {
        let mut pending = self.pending.lock().map_err(|_| UNAVAILABLE)?;
        pending.retain(|_, offer| offer.expires > now);
        let mut visible: Vec<&PendingOffer> = pending.values()
            .filter(|offer| &offer.scope == scope && offer.url.is_some()).collect();
        visible.sort_unstable_by_key(|offer| offer.expires);
        Ok(visible.into_iter().map(|offer| offer.page.clone()).collect())
    }

    // Claim only after the native view has checked its current conversation. Never use
    // this destination in a manual tab: guard installation belongs to BrowserService.
    pub(super) fn take(&self, scope: &ConversationBrowserScope, id: &str, now: Instant)
        -> Result<Url, &'static str>
    {
        let mut pending = self.pending.lock().map_err(|_| UNAVAILABLE)?;
        pending.retain(|_, offer| offer.expires > now);
        pending.get_mut(id).filter(|offer| &offer.scope == scope)
            .and_then(|offer| offer.url.take()).ok_or(UNAVAILABLE)
    }

    pub(super) fn destination(&self, scope: &ConversationBrowserScope, id: &str, now: Instant)
        -> Result<Url, &'static str>
    {
        let pending = self.pending.lock().map_err(|_| UNAVAILABLE)?;
        pending.get(id).filter(|offer| &offer.scope == scope && offer.expires > now)
            .and_then(|offer| offer.url.clone()).ok_or(UNAVAILABLE)
    }

    pub(super) fn retire(&self, scope: &ConversationBrowserScope) -> Result<(), &'static str> {
        self.pending.lock().map_err(|_| UNAVAILABLE)?.retain(|_, offer| &offer.scope != scope);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser_service::{test_conversation_scope, test_native_beichen_scope};

    #[test]
    fn presentation_is_scoped_and_one_time_without_serializing_the_destination() {
        let offers = ConversationPageOffers::default();
        let now = Instant::now();
        let scope = test_native_beichen_scope("261113134256-2", 7);
        let request = BrowserServiceOperationCorrelationRef::new("present".to_owned()).unwrap();
        let url = Url::parse("https://example.com/section?test=fixture#item").unwrap();
        let offer = offers.publish(&scope, &request, url.clone(), now).unwrap();
        assert_eq!(offers.publish(&scope, &request, url.clone(), now).unwrap(), offer);
        assert_eq!(serde_json::to_value(&offer).unwrap(), serde_json::json!({
            "id": offer.id, "origin": "https://example.com"
        }));
        let wrong_generation = test_native_beichen_scope("261113134256-2", 8);
        assert_eq!(offers.list(&scope, now).unwrap(), vec![offer.clone()]);
        assert!(offers.list(&wrong_generation, now).unwrap().is_empty());
        assert_eq!(offers.destination(&scope, &offer.id, now).unwrap(), url);
        assert!(offers.destination(&wrong_generation, &offer.id, now).is_err());
        assert!(offers.take(&wrong_generation, &offer.id, now).is_err());
        assert!(offers.take(&test_conversation_scope(), &offer.id, now).is_err());
        assert_eq!(offers.take(&scope, &offer.id, now).unwrap(), url);
        assert!(offers.list(&scope, now).unwrap().is_empty());
        assert!(offers.destination(&scope, &offer.id, now).is_err());
        assert!(offers.take(&scope, &offer.id, now).is_err());
        assert!(offers.publish(&scope, &request, url, now).is_err());
    }

    #[test]
    fn presentation_rejects_nonpublic_origins_and_expires_without_access() {
        let offers = ConversationPageOffers::default();
        let now = Instant::now();
        let scope = test_conversation_scope();
        let request = BrowserServiceOperationCorrelationRef::new("present".to_owned()).unwrap();
        for raw in ["http://127.0.0.1:8000/", "http://localhost/", "https://a:b@example.com/", "file:///example.html"] {
            assert!(offers.publish(&scope, &request, Url::parse(raw).unwrap(), now).is_err());
        }
        let url = Url::parse("https://example.com/").unwrap();
        let offer = offers.publish(&scope, &request, url.clone(), now).unwrap();
        assert!(offers.take(&scope, &offer.id, now + TTL).is_err());
        let offer = offers.publish(&scope, &request, url, now + TTL).unwrap();
        offers.retire(&scope).unwrap();
        assert!(offers.take(&scope, &offer.id, now + TTL).is_err());
    }
}
