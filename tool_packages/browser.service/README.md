# Browser Service Tools

`manifest.json` is the authoritative package definition shared by Beichen and
the LLM Workbench. Both adapters invoke the same authenticated Desktop host;
models cannot supply identity, browser profile, caller authority, script, or
filesystem inputs.

## Authorization

- A valid, unconfigured HTTP(S) origin is allowed by default. Invalid origins
  remain denied, and network safety checks still apply.
- Person-scoped explicit `denied`, `observe_only`, and `user_action_required`
  policies override that default. `observe_only` permits reads and captures,
  not actions or managed recipes. No stored restrictions are migrated away.
- Formal identity, personal-browser availability, caller admission, lease
  ownership, page generation, and artifact provenance remain required.
- Beichen's search/read/navigation and lease-lifecycle tools do not require
  repeated tool confirmations. Typed `Scroll`, `SetZoom`, and `SetViewport`
  actions also avoid confirmation. Click, type, select, press, unknown actions,
  and `browser_extract` retain consequential-action confirmation. This does not
  infer a form's risk from button text. An explicit `BeforeExecution` policy
  is always respected. Site permissions and tool confirmations are separate.

An explicit site refusal is a settled result, not a pending browser popup.
Its recovery entry is Browser menu > Agent site permissions. A personal-mode
availability refusal is a different error and must not request site approval.
Failure diagnostics expose only a requested origin, never credentials, URL
queries, fragments, private paths, or browser storage. The requested origin
does not claim to identify a blocked redirect's final origin.

## Results And Recipes

Transport success does not mean the browser operation succeeded. Adapters
inspect the typed `context.disposition` and preserve the receipt and known or
unknown outcome. Beichen returns a failed, cancelled, timed-out, or uncertain
tool result as appropriate; unknown side effects must be reconciled before
retrying.

The existing Beichen failed-result contract cannot carry content attachments.
For a partial failed/cancelled extraction it retains bounded artifact references
in the error and does not acknowledge bytes that were not delivered. Host
storage follows its existing expiry policy. Workbench results can retain the
full typed response and attached partial artifacts.

`browser_extract` accepts only a reference to an existing trusted host-managed
recipe. Recipes can perform page actions, so extraction is not classified as a
read-only routine operation. A missing recipe returns `recipe_not_configured`,
not `site_policy_denied`; ordinary page reading should use observe/find instead.
Production recipe administration is not wired. This repair does not create
recipes, expose an unvalidated management route, or accept executable content.

## Financial Hard Policy

The shared, packaged rule file is
`core/browser_security/financial_policy.json`. Its financial destination denial
applies to AI tools and manual Desktop browsing and cannot be overridden by
site `Allowed`, identity authority, or tool confirmation. Known payment domain
families, explicit financial host labels, normalized financial path segments,
SPA routes, and explicit route query values are denied. Ordinary merchant
catalog/product/cart URLs remain available. Search text and amounts in `q`
are not payment-page identifiers.

Provider-domain evidence comes from the [Alipay official portal](https://open.alipay.com/),
[WeChat Pay official SDK](https://github.com/wechatpay-apiv3/wechatpay-java/blob/main/README.md),
[WeChat Pay integration guidance](https://github.com/wechatpay-apiv3/wechatpay-skills/blob/main/wechatpay-payment-integration/SKILL.md),
and [Douyin Mall's published service disclosure](https://lf3-cdn-tos.draftstatic.com/obj/ies-hotsoon-draft/douyin_mall/thirdparty_sdk_qt.html?hide_nav_bar=1).
These are hostname evidence, not a stable, dedicated financial IP list.

Manual child creation now starts at `about:blank`, installs the native request
guard successfully, and only then navigates to the requested URL. Guard failure
closes that child instead of allowing an unguarded first load. The source-aware
WebView2 filter requires runtime 1.0.2365.46 or newer; unsupported installation
fails closed. See [Microsoft's filter API](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2_22).
Document/frame/dedicated-worker requests retain the controlled browser's exact
origin fence plus the financial hard gate. Shared/service-worker notifications
are broadcast across views in a shared environment, so their handlers apply
the same global financial URL gate rather than borrowing another view's origin
grant. Worker ownership isolation is not claimed.

Current/final URLs are checked again before DOM/text/pixel reads and before
artifact materialization. A document-start guard checks normal history/hash
SPA transitions; the read scripts recheck before touching the DOM. Workbench
HTTP reads and Sequence HTTP fetches check the original URL and redirects
before following them. The optional Sequence Playwright route uses context
request interception, document-start checks, and blocked service workers, as
recommended by [Playwright's routing API](https://playwright.dev/python/docs/api/class-browsercontext#browser-context-route).
Missing or invalid packaged rule data never silently enables browsing.

Nonlocal literal-IP destinations without classification evidence are denied
conservatively. This is not a socket/IP firewall: it does not pin WebView2 DNS
connections or cover arbitrary WebSocket/cache/browser-network paths. It does
not recognize every unknown bank/provider alias or financial content served at
an otherwise ordinary unchanged URL. Shared CDN IP ranges are not blocked as
if they were dedicated payment addresses. Existing projected artifact receipts
omit query/fragment details; legacy artifacts with financial content hidden
only there cannot be reclassified from that projection alone.

## Verification Boundary

Focused offline tests cover policy persistence and person isolation, all 16
published tools' confirmation contracts, typed business rejection projection,
safe recovery diagnostics, recipe configuration failure, and the Workbench
transport. They do not prove a live website's availability, successful login,
or real WebView navigation. No release binary or running identity settings are
modified by these tests.

Financial tests additionally use shared Rust/Python/JavaScript URL vectors,
fake page/context routes, packaged-resource loading, and a local HTTP fixture
that records requests and proves denied initial/redirect URLs are never loaded.
They are not a complete WebView2 runtime test of worker/frame/redirect/cache
delivery or manual first-load ordering.
