use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tauri::AppHandle;
use yichen_contracts::{
    ConfirmationRisk, YichenToolCallStatus, YichenToolConfirmationPolicy, YichenToolDefinition,
    YichenToolExecutionLimits, YichenToolExecutionMode, YichenToolIdentityKind, YichenToolPackage,
    YichenToolSideEffect, YichenToolWorkspaceScope,
};
use yichen_tool_executor::{
    YichenToolExecutionContext, YichenToolHandler, YichenToolHandlerOutcome,
};

pub(crate) const PROVIDER_MODULE: &str = "module.planning";
const PACKAGE_ID: &str = "yichen.planning";
const MANUAL: &str = "manual.planning";

struct ToolSpec {
    leaf: &'static str,
    branch: &'static str,
    label: &'static str,
    summary: &'static str,
    schema: Value,
    write: bool,
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}

fn specs() -> Vec<ToolSpec> {
    let text = json!({"type":"string"});
    let nullable_text = json!({"type":["string","null"]});
    let range = object(
        json!({"start_date":text,"end_date":text,"time_zone":text}),
        &["start_date", "end_date", "time_zone"],
    );
    let schedule = json!({"oneOf":[
        object(json!({"kind":{"const":"all_day"},"start_date":text,"end_date":text}),
            &["kind","start_date","end_date"]),
        object(json!({"kind":{"const":"timed"},"start_unix_ms":{"type":"integer"},
            "end_unix_ms":{"type":"integer"},"time_zone":text}),
            &["kind","start_unix_ms","end_unix_ms","time_zone"])
    ]});
    let status = json!({"enum":["todo","in_progress","completed"]});
    let page = object(
        json!({"cursor":nullable_text,"limit":{"type":"integer","minimum":1,"maximum":100}}),
        &["limit"],
    );
    let filters = object(
        json!({
            "kinds":{"type":"array","uniqueItems":true,"items":{"enum":["event","task"]}},
            "task_statuses":{"type":"array","uniqueItems":true,"items":status},
            "archive":{"enum":["active","archived","all"]},"parent_task_id":nullable_text,
            "roots_only":{"type":"boolean"},"undated_only":{"type":"boolean"}
        }),
        &[],
    );
    let precondition = object(
        json!({"target_type":{"const":"planning.item"},"target_id":text,
        "expected_revision":{"type":"integer","minimum":1}}),
        &["target_type", "target_id", "expected_revision"],
    );
    let mut result = vec![
        ToolSpec {
            leaf: "inspect",
            branch: "calendar",
            label: "日历概览",
            summary: "入口概览：少量日期范围内的日程和有日期任务摘要，以及不限日期的根任务与叶任务进度，不是穷尽查询。更多日期结果用 calendar.list，根任务或子任务筛选用 items.list；next_cursor 非空须续页。计划是日历的详细日期列表，不存在独立计划实体；结束日期不包含当天，完整正文用 item.get，不用摘要覆盖正文。",
            schema: object(
                json!({"range":range,"limit":{"type":"integer","minimum":1,"maximum":20}}),
                &["range", "limit"],
            ),
            write: false,
        },
        ToolSpec {
            leaf: "catalog.expand",
            branch: "root",
            label: "展开计划工具树",
            summary: "根目录只返回日历计划和记账两个分支；按需展开，不读取个人数据或注入所有参数。",
            schema: object(
                json!({"branch":{"enum":["root","calendar","finance"]}}),
                &[],
            ),
            write: false,
        },
        ToolSpec {
            leaf: "calendar.list",
            branch: "calendar",
            label: "按日期分页查询",
            summary: "按半开日期范围分页查询日程和有日期的任务，不返回无日期任务；可选预期截止日期不占用日程时间。next_cursor 非空须续页，完整正文用 item.get。",
            schema: object(
                json!({"range":range,"page":page,"filters":filters}),
                &["range", "page"],
            ),
            write: false,
        },
        ToolSpec {
            leaf: "items.list",
            branch: "calendar",
            label: "筛选事项与任务树",
            summary: "不设日期范围的事项筛选与任务树查询：查看根任务或指定父任务的直属子项，可按类型、状态、有效归档和无日期筛选，不是第二套按日期查询。next_cursor 非空须续页；任务进度按完整树的有效叶任务等权统计，不受分页影响。完整编辑前调用 item.get。",
            schema: object(json!({"page":page,"filters":filters}), &["page"]),
            write: false,
        },
        ToolSpec {
            leaf: "item.get",
            branch: "calendar",
            label: "读取完整事项",
            summary: "读取完整正文和当前 revision，编辑前必须使用本接口，不使用 notes_preview。",
            schema: object(json!({"item_id":text}), &["item_id"]),
            write: false,
        },
        ToolSpec {
            leaf: "operation.get",
            branch: "calendar",
            label: "查询修改回执",
            summary: "按原 mutation_id 查询已提交回执；传输失败或效果未确认时先查询，不生成新 mutation_id 重复修改。",
            schema: object(json!({"mutation_id":text}), &["mutation_id"]),
            write: false,
        },
    ];
    for (leaf, branch, label, extra, required) in [
        (
            "event.create",
            "calendar",
            "添加日程",
            json!({"schedule":schedule}),
            vec!["schedule"],
        ),
        (
            "event.update",
            "calendar",
            "修改日程",
            json!({"precondition":precondition,"schedule":schedule}),
            vec!["precondition", "schedule", "notes"],
        ),
        (
            "task.create",
            "calendar",
            "添加任务",
            json!({"body":text,"parent_task_id":nullable_text,"task_date":nullable_text}),
            vec![],
        ),
        (
            "task.update",
            "calendar",
            "修改任务",
            json!({"precondition":precondition,"body":text,"parent_task_id":nullable_text,"task_date":nullable_text}),
            vec!["precondition", "parent_task_id", "task_date", "body", "notes"],
        ),
    ] {
        let mut properties = json!({"mutation_id":text,"title":text,"notes":text});
        properties
            .as_object_mut()
            .expect("object")
            .extend(extra.as_object().expect("object").clone());
        let mut required_fields = vec!["mutation_id", "title"];
        required_fields.extend(required);
        result.push(ToolSpec {leaf,branch,label,summary:"按核心管理员请求修改个人计划。mutation_id 标识一次修改；重试使用同一 ID 和相同参数。修改使用 item.get 的当前 revision 与完整正文；revision 冲突重新读取后确认，不覆盖其他修改。全天结束日期为不包含当天。",schema:object(properties,&required_fields),write:true});
    }
    let write_variants = result
        .iter()
        .filter(|spec| {
            matches!(
                spec.leaf,
                "event.create" | "event.update" | "task.create" | "task.update"
            )
        })
        .map(|spec| {
            object(
                json!({"operation":{"const":spec.leaf},"payload":spec.schema}),
                &["operation", "payload"],
            )
        })
        .collect::<Vec<_>>();
    result.retain(|spec| !spec.write);
    result.extend([
        ToolSpec {leaf:"recurrence.list",branch:"calendar",label:"查看重复安排",summary:"按日期范围查看重复规则与本次事项，has_more 表示结果未完整，不能把未返回项当成不存在。",schema:object(json!({"range":range,"limit":{"type":"integer","minimum":1,"maximum":1000},"item_id":nullable_text,"archive":{"enum":["active","archived","all"]}}), &["range","limit"]),write:false},
        ToolSpec {leaf:"finance.records.list",branch:"finance",label:"查看收支",summary:"按日期、收支方向、分类和有效币种分页查看已发生的收支流水，不是预算额度或预计消费。保留原金额及明确的手动换算结果，不自动换算或混加币种；next_cursor 非空表示尚有结果，当前页不等于完整区间总额。",schema:object(json!({"range":range,"page":page,"archive":{"enum":["active","archived","all"]},"direction":{"type":["string","null"],"enum":["income","expense",null]},"effective_currency":nullable_text,"category":nullable_text,"search":nullable_text,"min_amount":nullable_text,"max_amount":nullable_text}), &["range","page"]),write:false},
        ToolSpec {leaf:"finance.budgets.list",branch:"finance",label:"查看预算",summary:"分页查看与日期范围相交的预算额度，以及各预算自身完整周期、币种和分类下的实际支出、剩余额度与超支状态；预算不是钱包余额，重叠预算不累加成总剩余。next_cursor 非空需继续分页，不设置或修改预算。",schema:object(json!({"range":range,"page":page,"archive":{"enum":["active","archived","all"]},"direction":{"type":["string","null"],"enum":["income","expense",null]},"effective_currency":nullable_text,"category":nullable_text,"search":nullable_text,"min_amount":nullable_text,"max_amount":nullable_text}), &["range","page"]),write:false},
        ToolSpec {leaf:"calendar.write",branch:"calendar",label:"写入日历计划",summary:"唯一写入入口：仅新建及修改日程、任务，operation 为披露的四种之一。任务区分标题、内容 body、备注 notes，只有可选预期截止日期 task_date 与同 scope 父任务；不接受进度、状态、时间安排或独立计划。修改先读取完整事项及当前 revision，不能用摘要覆盖正文；不支持完成、删除、归档、记账或预算修改。",schema:json!({"type":"object","oneOf":write_variants}),write:true},
    ]);
    result
}

fn catalog_branch(branch: &str) -> Value {
    let tools = specs().into_iter().filter(|spec| spec.branch == branch && branch != "root")
        .map(|spec| json!({"tool_id":format!("{PACKAGE_ID}.{}",spec.leaf),"name":spec.label,"summary":spec.summary}))
        .collect::<Vec<_>>();
    json!({"branch":branch,"branches":["calendar","finance"],"tools":tools})
}

fn route_call(
    leaf: &str,
    arguments: Value,
    trace_id: &str,
) -> Result<(String, Value), yichen_contracts::ErrorEnvelope> {
    if leaf != "calendar.write" {
        return Ok((format!("planning.{leaf}"), arguments));
    }
    let operation = arguments
        .get("operation")
        .and_then(Value::as_str)
        .filter(|operation| {
            matches!(
                *operation,
                "event.create" | "event.update" | "task.create" | "task.update"
            )
        })
        .ok_or_else(|| super::error::request_invalid(trace_id, "operation"))?;
    if arguments.as_object().is_none_or(|value| value.len() != 2) {
        return Err(super::error::request_invalid(trace_id, "payload"));
    }
    let payload = arguments
        .get("payload")
        .filter(|value| value.is_object())
        .cloned()
        .ok_or_else(|| super::error::request_invalid(trace_id, "payload"))?;
    Ok((format!("planning.{operation}"), payload))
}

fn permission_guidance(write: bool) -> &'static str {
    if write {
        "修改规则：写入、删除、归档、恢复、确认结算等改变记录的操作，应由核心管理员提出或授权；北辰自主修改应具备相应权限。读取许可不等于修改许可，遵守框架已有的精确操作确认流程。"
    } else {
        "读取规则：核心管理员与北辰默认可读取，北辰未启用核心管理员权限时仍可读取。个人日历、计划和账目不建议透露给所有者之外的人，由北辰判断披露范围，必要时先征得所有者同意。"
    }
}

pub(crate) fn package() -> Result<YichenToolPackage, &'static str> {
    let mut tools = specs()
        .into_iter()
        .map(|spec| YichenToolDefinition {
            tool_id: format!("{PACKAGE_ID}.{}", spec.leaf),
            package_id: PACKAGE_ID.to_owned(),
            version: "1.0.0".to_owned(),
            display_name: spec.label.to_owned(),
            summary: format!("{} {}", spec.summary, permission_guidance(spec.write)),
            input_schema: spec.schema,
            output_schema: json!({"type":"object"}),
            execution_mode: YichenToolExecutionMode::Immediate,
            side_effect: if spec.write {
                YichenToolSideEffect::Write
            } else {
                YichenToolSideEffect::Read
            },
            risk: if spec.write {
                ConfirmationRisk::Consequential
            } else {
                ConfirmationRisk::Routine
            },
            confirmation_policy: if spec.write {
                YichenToolConfirmationPolicy::BeforeExecution
            } else {
                YichenToolConfirmationPolicy::NotRequired
            },
            workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
            identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
            required_permissions: vec![],
            execution_limits: Some(YichenToolExecutionLimits {
                timeout_ms: 30_000,
                max_result_bytes: 524_288,
                max_concurrency: 1,
            }),
            manual_ref: MANUAL.to_owned(),
            provider_module: PROVIDER_MODULE.to_owned(),
        })
        .collect::<Vec<_>>();
    tools.sort_by(|a, b| a.tool_id.cmp(&b.tool_id));
    let package = YichenToolPackage {package_id:PACKAGE_ID.to_owned(),version:"1.0.0".to_owned(),
        display_name:"计划".to_owned(),summary:"日历为主轴的个人计划。先 inspect 查看近期摘要，catalog.expand 展开工具树；北辰默认可读，修改按核心管理员授权规则；不建议向所有者之外的人披露私人内容。".to_owned(),
        manual_ref:MANUAL.to_owned(),provider_module:PROVIDER_MODULE.to_owned(),tools};
    package
        .validate()
        .map_err(|_| "planning.tool_package_invalid")?;
    Ok(package)
}

pub(crate) fn handlers(
    app: Arc<Mutex<Option<AppHandle>>>,
) -> Vec<(String, Box<dyn YichenToolHandler>)> {
    specs()
        .into_iter()
        .map(|spec| {
            (
                format!("{PACKAGE_ID}.{}", spec.leaf),
                Box::new(Handler {
                    app: Arc::clone(&app),
                    leaf: spec.leaf,
                }) as Box<dyn YichenToolHandler>,
            )
        })
        .collect()
}

struct Handler {
    app: Arc<Mutex<Option<AppHandle>>>,
    leaf: &'static str,
}

impl YichenToolHandler for Handler {
    fn execute(
        &self,
        context: &YichenToolExecutionContext,
        arguments: &Value,
    ) -> YichenToolHandlerOutcome {
        if self.leaf == "catalog.expand" {
            let branch = arguments
                .get("branch")
                .and_then(Value::as_str)
                .unwrap_or("root");
            return YichenToolHandlerOutcome::Succeeded(catalog_branch(branch));
        }
        let app = self.app.lock().ok().and_then(|app| app.clone());
        let Some(app) = app else {
            return YichenToolHandlerOutcome::Failed {
                status: YichenToolCallStatus::Failed,
                error: super::unavailable_error(&context.trace_id),
            };
        };
        let (operation, payload) = match route_call(self.leaf, arguments.clone(), &context.trace_id)
        {
            Ok(call) => call,
            Err(error) => {
                return YichenToolHandlerOutcome::Failed {
                    status: YichenToolCallStatus::Failed,
                    error,
                };
            }
        };
        match super::execute(
            &app,
            Some((&context.actor_id, &context.workspace_id)),
            &operation,
            payload,
            &context.trace_id,
        ) {
            Ok(value) => YichenToolHandlerOutcome::Succeeded(value),
            Err(error) => YichenToolHandlerOutcome::Failed {
                status: YichenToolCallStatus::Failed,
                error,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use yichen_contracts::{
        YichenToolGatewayDescribeRequest, YichenToolGatewayInvokeRequest,
        YichenToolGatewayPreparation, YichenToolGatewayPrepareRequest, YichenToolPreparationStatus,
    };
    use yichen_tool_executor::{SystemToolClock, ToolAuditWriteError, YichenToolAuditPort};
    use yichen_tool_gateway::{EmptyTaskQueryPort, ToolGatewayErrorKind, YichenToolGateway};
    use yichen_tool_registry::{YichenToolCallerPrincipal, YichenToolVisibilityContext};

    const TRACE: &str = "11111111111111111111111111111111";
    type TestGateway = YichenToolGateway<Audit, SystemToolClock, EmptyTaskQueryPort>;

    struct Audit;
    impl YichenToolAuditPort for Audit {
        fn append(
            &mut self,
            _: yichen_contracts::YichenToolAuditRecord,
        ) -> Result<(), ToolAuditWriteError> {
            Ok(())
        }
    }

    struct CountedHandler {
        calls: Arc<AtomicUsize>,
        inner: Box<dyn YichenToolHandler>,
    }

    impl YichenToolHandler for CountedHandler {
        fn execute(
            &self,
            context: &YichenToolExecutionContext,
            arguments: &Value,
        ) -> YichenToolHandlerOutcome {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.inner.execute(context, arguments)
        }
    }

    fn visibility() -> YichenToolVisibilityContext {
        YichenToolVisibilityContext {
            actor_id: "person-01".to_owned(),
            workspace_id: "workspace-01".to_owned(),
            caller_principal: YichenToolCallerPrincipal::system("module.planning_test")
                .expect("principal"),
            workspace_scope: YichenToolWorkspaceScope::Personal,
            identity_kind: YichenToolIdentityKind::FormalDevice,
            visible_provider_modules: None,
            granted_permissions: BTreeSet::new(),
        }
    }

    fn gateway(calls: Arc<AtomicUsize>) -> TestGateway {
        let mut gateway = YichenToolGateway::new(Audit, SystemToolClock, EmptyTaskQueryPort);
        gateway
            .replace_packages(vec![package().expect("planning package")])
            .expect("register planning package");
        for (tool_id, handler) in handlers(Arc::new(Mutex::new(None))) {
            gateway
                .register_handler(
                    tool_id,
                    Box::new(CountedHandler {
                        calls: Arc::clone(&calls),
                        inner: handler,
                    }),
                )
                .expect("register real planning handler");
        }
        gateway
    }

    fn prepare(
        gateway: &mut TestGateway,
        visibility: &YichenToolVisibilityContext,
        invocation_id: &str,
        tool_id: &str,
        arguments: Value,
    ) -> YichenToolGatewayPreparation {
        let catalog = gateway
            .visible_catalog(visibility)
            .expect("visible catalog");
        let disclosure = gateway
            .describe(
                visibility,
                &YichenToolGatewayDescribeRequest {
                    catalog: catalog.catalog,
                    tool_id: tool_id.to_owned(),
                },
            )
            .expect("real tool disclosure");
        gateway
            .prepare(
                visibility,
                &YichenToolGatewayPrepareRequest {
                    invocation_id: invocation_id.to_owned(),
                    tool_id: tool_id.to_owned(),
                    catalog: disclosure.receipt.catalog.clone(),
                    disclosure: disclosure.receipt,
                    arguments,
                    idempotency: None,
                },
                TRACE,
            )
            .expect("prepare disclosed planning call")
    }

    #[test]
    fn planning_gateway_catalog_expand_roundtrip() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut gateway = gateway(Arc::clone(&calls));
        let visibility = visibility();
        for (index, branch) in ["root", "calendar", "finance"].into_iter().enumerate() {
            let prepared = prepare(
                &mut gateway,
                &visibility,
                &format!("planning-navigation-{branch}"),
                "yichen.planning.catalog.expand",
                json!({"branch":branch}),
            );
            prepared.validate().expect("valid preparation");
            assert_eq!(prepared.status, YichenToolPreparationStatus::Ready);
            assert!(prepared.confirmation.is_none());
            assert_eq!(calls.load(Ordering::Relaxed), index);
            let request = YichenToolGatewayInvokeRequest {
                preparation_id: prepared.preparation_id,
                user_confirmed: false,
            };
            assert_eq!(
                gateway
                    .prepared_tool_id(&visibility, &request)
                    .expect("prepared navigation target"),
                "yichen.planning.catalog.expand"
            );
            let result = gateway
                .invoke(&visibility, &request, TRACE)
                .expect("invoke real catalog handler");
            result.validate().expect("valid gateway result");
            assert_eq!(result.status, YichenToolCallStatus::Succeeded);
            assert_eq!(calls.load(Ordering::Relaxed), index + 1);
            let output = result.output.expect("navigation output");
            assert_eq!(output["branch"], branch);
            assert_eq!(output["branches"], json!(["calendar", "finance"]));
            let expected: &[&str] = match branch {
                "root" => &[],
                "calendar" => &[
                    "yichen.planning.inspect",
                    "yichen.planning.calendar.list",
                    "yichen.planning.items.list",
                    "yichen.planning.item.get",
                    "yichen.planning.operation.get",
                    "yichen.planning.recurrence.list",
                    "yichen.planning.calendar.write",
                ],
                "finance" => &[
                    "yichen.planning.finance.records.list",
                    "yichen.planning.finance.budgets.list",
                ],
                _ => unreachable!(),
            };
            let actual = output["tools"]
                .as_array()
                .expect("tool summaries")
                .iter()
                .map(|tool| tool["tool_id"].as_str().expect("canonical tool id"))
                .collect::<BTreeSet<_>>();
            assert_eq!(actual, expected.iter().copied().collect::<BTreeSet<_>>());
            assert_eq!(
                gateway
                    .prepared_tool_id(&visibility, &request)
                    .expect_err("navigation ticket consumed exactly once")
                    .kind(),
                ToolGatewayErrorKind::PreparationUnknown
            );
        }
    }

    #[test]
    fn planning_gateway_preparation_is_bound_to_actor_workspace_and_principal() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut gateway = gateway(Arc::clone(&calls));
        let owner = visibility();
        let prepared = prepare(
            &mut gateway,
            &owner,
            "planning-scope-bound-navigation",
            "yichen.planning.catalog.expand",
            json!({"branch":"root"}),
        );
        let request = YichenToolGatewayInvokeRequest {
            preparation_id: prepared.preparation_id,
            user_confirmed: false,
        };
        let mut other_actor = owner.clone();
        other_actor.actor_id = "person-02".to_owned();
        let mut other_workspace = owner.clone();
        other_workspace.workspace_id = "workspace-02".to_owned();
        let mut other_principal = owner.clone();
        other_principal.caller_principal =
            YichenToolCallerPrincipal::system("module.planning_other_test")
                .expect("other principal");
        for changed in [other_actor, other_workspace, other_principal] {
            assert_eq!(
                gateway
                    .prepared_tool_id(&changed, &request)
                    .expect_err("changed scope cannot inspect the prepared target")
                    .kind(),
                ToolGatewayErrorKind::PreparationScopeMismatch
            );
            assert_eq!(
                gateway
                    .invoke(&changed, &request, TRACE)
                    .expect_err("changed scope cannot execute the real handler")
                    .kind(),
                ToolGatewayErrorKind::PreparationScopeMismatch
            );
            assert_eq!(calls.load(Ordering::Relaxed), 0);
            assert_eq!(
                gateway
                    .prepared_tool_id(&owner, &request)
                    .expect("rejected scope did not consume the original ticket"),
                "yichen.planning.catalog.expand"
            );
        }
        let result = gateway
            .invoke(&owner, &request, TRACE)
            .expect("original scope can still use its ticket");
        result.validate().expect("valid owner result");
        assert_eq!(result.status, YichenToolCallStatus::Succeeded);
        assert_eq!(result.output.expect("navigation output")["branch"], "root");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn planning_gateway_calendar_write_requires_confirmation() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut gateway = gateway(Arc::clone(&calls));
        let visibility = visibility();
        let prepared = prepare(
            &mut gateway,
            &visibility,
            "planning-unconfirmed-write",
            "yichen.planning.calendar.write",
            json!({
                "operation":"task.create",
                "payload":{"mutation_id":"planning-unconfirmed-write","title":"Unconfirmed task"}
            }),
        );
        prepared
            .validate()
            .expect("valid consequential preparation");
        assert_eq!(
            prepared.status,
            YichenToolPreparationStatus::ConfirmationRequired
        );
        assert!(prepared.confirmation.is_some());
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert_eq!(
            gateway
                .invoke(
                    &visibility,
                    &YichenToolGatewayInvokeRequest {
                        preparation_id: prepared.preparation_id,
                        user_confirmed: false,
                    },
                    TRACE,
                )
                .expect_err("unconfirmed write cannot enter the real business handler")
                .kind(),
            ToolGatewayErrorKind::ConfirmationRequired
        );
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn every_disclosed_wire_shape_reaches_the_real_typed_adapter() {
        let mut gateway = YichenToolGateway::new(Audit, SystemToolClock, EmptyTaskQueryPort);
        gateway
            .replace_packages(vec![package().expect("package")])
            .expect("registry");
        let visibility = YichenToolVisibilityContext {
            actor_id: "person-01".to_owned(),
            workspace_id: "workspace-01".to_owned(),
            caller_principal: YichenToolCallerPrincipal::system("module.planning_test")
                .expect("principal"),
            workspace_scope: YichenToolWorkspaceScope::Personal,
            identity_kind: YichenToolIdentityKind::FormalDevice,
            visible_provider_modules: None,
            granted_permissions: BTreeSet::new(),
        };
        let range =
            json!({"start_date":"2026-10-01","end_date":"2026-10-08","time_zone":"Asia/Hong_Kong"});
        let page = json!({"limit":20});
        let condition =
            json!({"target_type":"planning.item","target_id":"pln_1","expected_revision":1});
        let schedule = json!({"kind":"all_day","start_date":"2026-10-01","end_date":"2026-10-02"});
        let title = "测试事项";
        for (leaf, arguments) in [
            ("inspect", json!({"range":range,"limit":8})),
            ("calendar.list", json!({"range":range,"page":page})),
            ("items.list", json!({"page":page})),
            ("item.get", json!({"item_id":"pln_1"})),
            ("operation.get", json!({"mutation_id":"mutation-01"})),
            (
                "event.create",
                json!({"mutation_id":"mutation-01","title":title,"schedule":schedule}),
            ),
            (
                "event.update",
                json!({"mutation_id":"mutation-01","precondition":condition,"title":title,"notes":"完整正文","schedule":schedule}),
            ),
            (
                "task.create",
                json!({"mutation_id":"mutation-01","title":title}),
            ),
            (
                "task.update",
                json!({"mutation_id":"mutation-01","precondition":condition,"title":title,"body":"任务内容","notes":"完整正文","parent_task_id":null,"task_date":null}),
            ),
            ("recurrence.list", json!({"range":range,"limit":20})),
            ("finance.records.list", json!({"range":range,"page":page})),
            ("finance.budgets.list", json!({"range":range,"page":page})),
        ] {
            let write = matches!(
                leaf,
                "event.create" | "event.update" | "task.create" | "task.update"
            );
            let published_leaf = if write { "calendar.write" } else { leaf };
            let arguments = if write {
                json!({"operation":leaf,"payload":arguments})
            } else {
                arguments
            };
            let tool_id = format!("{PACKAGE_ID}.{published_leaf}");
            let catalog = gateway.visible_catalog(&visibility).expect("catalog");
            let disclosure = gateway
                .describe(
                    &visibility,
                    &yichen_contracts::YichenToolGatewayDescribeRequest {
                        catalog: catalog.catalog,
                        tool_id: tool_id.clone(),
                    },
                )
                .expect("disclosure");
            let prepared = gateway
                .prepare(
                    &visibility,
                    &yichen_contracts::YichenToolGatewayPrepareRequest {
                        invocation_id: "test-call".to_owned(),
                        tool_id,
                        catalog: disclosure.receipt.catalog.clone(),
                        disclosure: disclosure.receipt,
                        arguments: arguments.clone(),
                        idempotency: None,
                    },
                    "11111111111111111111111111111111",
                )
                .unwrap_or_else(|error| panic!("{leaf}: {error}"));
            assert_eq!(
                prepared.status,
                if write {
                    yichen_contracts::YichenToolPreparationStatus::ConfirmationRequired
                } else {
                    yichen_contracts::YichenToolPreparationStatus::Ready
                }
            );
            let (operation, payload) = route_call(
                published_leaf,
                arguments,
                "11111111111111111111111111111111",
            )
            .expect("bounded route");
            assert!(
                super::super::dispatch::Request::parse(
                    &operation,
                    payload,
                    "11111111111111111111111111111111"
                )
                .is_ok(),
                "{leaf}"
            );
        }
    }
    #[test]
    fn tree_and_handlers_share_exact_real_tools() {
        let package = package().expect("valid package");
        let handlers = handlers(Arc::new(Mutex::new(None)));
        let expected = [
            "yichen.planning.catalog.expand",
            "yichen.planning.inspect",
            "yichen.planning.calendar.list",
            "yichen.planning.items.list",
            "yichen.planning.item.get",
            "yichen.planning.operation.get",
            "yichen.planning.recurrence.list",
            "yichen.planning.calendar.write",
            "yichen.planning.finance.records.list",
            "yichen.planning.finance.budgets.list",
        ]
        .into_iter()
        .collect::<BTreeSet<_>>();
        let published = package
            .tools
            .iter()
            .map(|tool| tool.tool_id.as_str())
            .collect::<BTreeSet<_>>();
        let registered = handlers
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<BTreeSet<_>>();
        assert_eq!(package.tools.len(), 10);
        assert_eq!(handlers.len(), 10);
        assert_eq!(published, expected);
        assert_eq!(registered, expected);
        let expanded = ["calendar", "finance"]
            .into_iter()
            .flat_map(|branch| {
                catalog_branch(branch)["tools"]
                    .as_array()
                    .expect("branch tools")
                    .iter()
                    .map(|tool| tool["tool_id"].as_str().expect("tool id").to_owned())
                    .collect::<Vec<_>>()
            })
            .chain(std::iter::once("yichen.planning.catalog.expand".to_owned()))
            .collect::<BTreeSet<_>>();
        assert_eq!(
            expanded,
            expected
                .iter()
                .map(|id| (*id).to_owned())
                .collect::<BTreeSet<_>>()
        );
        assert_eq!(
            package
                .tools
                .iter()
                .filter(|tool| tool.side_effect == YichenToolSideEffect::Write)
                .map(|tool| tool.tool_id.as_str())
                .collect::<Vec<_>>(),
            vec!["yichen.planning.calendar.write"]
        );
        for tool in &package.tools {
            assert!(tool.summary.contains(permission_guidance(
                tool.side_effect == YichenToolSideEffect::Write
            )));
            assert!(tool.required_permissions.is_empty());
        }
    }

    #[test]
    fn removed_finance_tools_are_unavailable_but_native_commands_remain() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut gateway = gateway(Arc::clone(&calls));
        let visibility = visibility();
        let catalog = gateway.visible_catalog(&visibility).expect("catalog");
        let range =
            json!({"start_date":"2026-10-01","end_date":"2026-10-08","time_zone":"Asia/Hong_Kong"});
        for (leaf, arguments) in [
            ("finance.settings.get", json!({})),
            (
                "finance.get",
                json!({"kind":"record","entity_id":"record-01"}),
            ),
            ("finance.statistics", json!({"range":range})),
        ] {
            let tool_id = format!("{PACKAGE_ID}.{leaf}");
            assert!(!catalog.tools.iter().any(|tool| tool.tool_id == tool_id));
            assert_eq!(
                gateway
                    .describe(
                        &visibility,
                        &YichenToolGatewayDescribeRequest {
                            catalog: catalog.catalog.clone(),
                            tool_id,
                        },
                    )
                    .expect_err("removed finance tool cannot be disclosed")
                    .kind(),
                ToolGatewayErrorKind::RegistryRejected
            );
            let operation = format!("planning.{leaf}");
            assert_eq!(
                super::super::native_operation(&operation).expect("retained native command"),
                operation
            );
            assert!(
                super::super::dispatch::Request::parse(&operation, arguments, TRACE).is_ok(),
                "{operation}"
            );
        }
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn root_is_navigation_only_and_removed_writes_cannot_be_routed() {
        assert!(
            catalog_branch("root")["tools"]
                .as_array()
                .expect("tools")
                .is_empty()
        );
        assert_eq!(
            catalog_branch("root")["branches"],
            json!(["calendar", "finance"])
        );
        let package = package().expect("package");
        for operation in [
            "archive",
            "restore",
            "task.schedule",
            "task.complete",
            "plan.create",
            "plan.update",
            "reminder.create",
            "reminder.update",
            "reminder.list",
            "reminder.dismiss",
            "reminder.snooze",
            "reminder.missed.ack",
            "finance.record.create",
            "finance.purchase.settle",
            "finance.settings.update",
            "sql.execute",
        ] {
            assert!(
                !package
                    .tools
                    .iter()
                    .any(|tool| tool.tool_id == format!("{PACKAGE_ID}.{operation}"))
            );
            assert!(
                route_call(
                    "calendar.write",
                    json!({"operation":operation,"payload":{}}),
                    "11111111111111111111111111111111"
                )
                .is_err()
            );
        }
        assert!(
            route_call(
                "calendar.write",
                json!({"operation":"plan.create","payload":{},"owner_id":"fake"}),
                "11111111111111111111111111111111"
            )
            .is_err()
        );
    }

    #[test]
    fn installed_framework_package_has_only_one_write_provider() {
        let packages = crate::beichen::desktop_base_tool_packages().expect("framework packages");
        let planning = packages
            .iter()
            .filter(|package| package.package_id == PACKAGE_ID)
            .collect::<Vec<_>>();
        assert_eq!(planning.len(), 1);
        assert_eq!(planning[0].provider_module, PROVIDER_MODULE);
        assert!(
            planning[0]
                .tools
                .iter()
                .all(|tool| tool.provider_module == PROVIDER_MODULE)
        );
        assert_eq!(
            planning[0]
                .tools
                .iter()
                .filter(|tool| tool.side_effect == YichenToolSideEffect::Write)
                .count(),
            1
        );
    }
}
