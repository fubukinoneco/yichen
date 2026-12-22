"""Correlate an owner-local Module Task with its native Workbench receipts."""

import re
import time

from .storage import atomic_json


_EXECUTION = re.compile(r"task:[0-9a-f]{64}\Z")
_REPORT = re.compile(r"terminal-report:[0-9a-f]{64}\Z")
PORT = "port:llm-workbench-module-v2"


def task_request(operation, **fields):
    return {"schema_version": "2.0", "operation": f"llm.task.{operation}", **fields}


def matches(pattern, text):
    return isinstance(text, str) and pattern.fullmatch(text) is not None


def error_code(error, fallback):
    return getattr(error, "code", None) or fallback


def refused_submission(code):
    return code in {
        "llm.workbench.private_tool.rejected_before_adoption",
        "resource_manager.database_slice_request_invalid",
        "resource_manager.database_slice_tool_route_unavailable",
        "resource_manager.database_slice_tool_prepare_unavailable",
        "resource_manager.database_slice_runtime_changed",
        "resource_manager.database_slice_capacity",
        "resource.database_index.ocr_port_unavailable",
        "resource.database_index.ocr_route_changed",
    }


class ModuleTaskError(RuntimeError):
    def __init__(self, code, detail=None, *, outcome_unknown=False):
        super().__init__(detail or code)
        self.code = code
        self.detail = detail
        self.outcome_unknown = outcome_unknown


class ModuleTaskReceipts:
    """The external ID is created once; reconciliation only observes that ID."""

    def __init__(self, invoke, inspect_loan, stop, *, domain, error_type=ModuleTaskError):
        self._invoke = invoke
        self._inspect_loan = inspect_loan
        self._stop = stop
        self._prefix = "resource_manager." + domain + "_"
        self._ack_prefix = domain.replace("_", "-") + "-ack-"
        self._error = error_type

    def _task(self, external, operation, **fields):
        return self._invoke(task_request(operation, **fields), external_task_ref=external)

    @staticmethod
    def save(path, row, **updates):
        updated = {**row, **updates}
        atomic_json(path, updated)
        row.update(updates)

    def submit(self, row, path, request, worksheet):
        try:
            response = self._invoke(request, external_task_ref=row["external_task_ref"],
                                    runtime_instance_ref=row["runtime_instance_ref"], worksheet=worksheet)
        except (RuntimeError, ValueError) as error:
            code = error_code(error, self._prefix + "submit_unconfirmed")
            refused = refused_submission(code) and not getattr(error, "outcome_unknown", False)
            self.save(path, row, phase="refused" if refused else "submit_unconfirmed", error_code=code)
            if refused:
                detail = {
                    "resource_manager.database_slice_runtime_changed": "提交前工作台已切换，未发送任务。请重新发起。",
                    "resource_manager.database_slice_capacity": "未确认的原任务已满，请先复核原任务。未发送新任务。",
                }.get(code, "任务未被接纳。")
                raise self._error(code, detail) from error
            return
        if (not isinstance(response, dict) or response.get("caller_idempotency_key") != row["external_task_ref"]
                or response.get("task_port_ref") != PORT):
            self.save(path, row, phase="submit_unconfirmed")
            return
        execution = response.get("execution_ref")
        if response.get("admitted") is False and execution is None:
            code = (response.get("error") or {}).get("code", self._prefix + "not_admitted")
            self.save(path, row, phase="refused", submit_receipt=response, error_code=code)
            raise self._error(code, "任务未被接纳。")
        if response.get("admitted") is not True or not matches(_EXECUTION, execution):
            self.save(path, row, phase="submit_unconfirmed")
            return
        self.save(path, row, phase="admitted", execution_ref=execution, submit_receipt=response, error_code=None)

    def settle(self, row, path, complete, *, cancelled=None):
        if row["phase"] in {"submitting", "submit_unconfirmed", "admitted"}:
            report = self._wait_report(row, path, cancelled)
            terminal = report["terminal_disposition"]
            if terminal == "completed" and cancelled is not None and cancelled.is_set():
                code, detail = self._prefix + "cancelled", "已取消数据库发布。"
            elif terminal == "completed":
                code, detail = complete(report)
            else:
                code, detail = self._prefix + terminal, report["result_summary"]
            self.save(path, row, phase="ack_pending", terminal_report=report, error_code=code, error_detail=detail)
        if row["phase"] == "ack_pending":
            self.save(path, row, phase="await_release", ack_receipt=self._ack(row))
        if row["phase"] == "await_release":
            release = self._wait_release(row)
            self.save(path, row, phase="failed" if row["error_code"] else "settled", tool_release=release)
        if row.get("error_code"):
            raise self._error(row["error_code"], row.get("error_detail"))

    def _wait_report(self, row, path, cancelled):
        external = row["external_task_ref"]
        execution = row.get("execution_ref")
        if execution is None:
            execution = self._inspect_loan(external).get("execution_ref")
            if not matches(_EXECUTION, execution):
                report = self._pull(external)
                if report is None:
                    raise self._error(self._prefix + "submit_unconfirmed",
                                      "尚不能确认原任务是否接纳；不会重新提交。", outcome_unknown=True)
                self.save(path, row, phase="admitted", execution_ref=report["execution_ref"])
                return report
            self.save(path, row, phase="admitted", execution_ref=execution)
        terminal_seen = None
        interval = 1.0
        while not self._stop.is_set():
            if cancelled is not None and cancelled.is_set() and not row.get("cancel_requested"):
                # Fence the original attempt before dispatch. A lost cancel response
                # must not trigger a different task or change a terminal report.
                self.save(path, row, cancel_requested=True)
                self._task(external, "cancel", execution_ref=execution,
                           caller_idempotency_key="database-slice-cancel-" + external,
                           reason="User cancelled database indexing")
            response = self._task(external, "get", execution_ref=execution)
            summary = response.get("task")
            if (response.get("execution_ref") != execution or not isinstance(summary, dict)
                    or summary.get("execution_ref") != execution or summary.get("task_port_ref") != PORT):
                raise self._error(self._prefix + "task_unconfirmed", "当前无法确认原任务状态。", outcome_unknown=True)
            if summary.get("lifecycle_state") == "terminal":
                terminal = summary.get("terminal_disposition")
                if report := self._pull(external, execution):
                    if report["terminal_disposition"] != terminal:
                        raise self._error(self._prefix + "report_mismatch", outcome_unknown=True)
                    return report
                if terminal_seen is None:
                    terminal_seen = time.monotonic()
                if time.monotonic() - terminal_seen > 12:
                    raise self._error(self._prefix + "report_unconfirmed", "原任务已结束，尚未取得对应终报。",
                                      outcome_unknown=True)
            self._stop.wait(interval)
            interval = min(4.0, interval + 0.5)
        raise self._error(self._prefix + "observation_paused", outcome_unknown=True)

    def _pull(self, external, execution=None):
        response = self._task(external, "terminal-report.pull", **({"execution_ref": execution, "limit": 1} if execution
                                                        else {"limit": 10}))
        reports = response.get("reports")
        if not isinstance(reports, list):
            raise self._error(self._prefix + "report_mismatch", outcome_unknown=True)
        if execution is None:
            reports = [report for report in reports if report.get("external_task_ref") == external]
        if not reports:
            return None
        report = reports[0]
        if (len(reports) != 1 or report.get("schema_version") != "terminal-report.v1"
                or not matches(_REPORT, report.get("report_ref")) or not matches(_EXECUTION, report.get("execution_ref"))
                or (execution is not None and report["execution_ref"] != execution) or report.get("task_port_ref") != PORT
                or report.get("external_task_ref") != external
                or report.get("terminal_disposition") not in {"completed", "failed", "blocked", "cancelled"}):
            raise self._error(self._prefix + "report_mismatch", outcome_unknown=True)
        return report

    def _ack(self, row):
        key = self._ack_prefix + row["external_task_ref"]
        report_ref = row["terminal_report"]["report_ref"]
        reason = row["error_code"]
        disposition = "dropped" if reason else "accepted"
        ack = self._task(row["external_task_ref"], "terminal-report.ack", caller_idempotency_key=key, report_ref=report_ref,
                         disposition=disposition, **({"reason": reason} if reason else {}))
        if (ack.get("caller_idempotency_key") != key or ack.get("report_ref") != report_ref
                or ack.get("disposition") != disposition or ack.get("acknowledged") is not True
                or ack.get("error") is not None):
            raise self._error(self._prefix + "ack_unconfirmed", outcome_unknown=True)
        return ack

    def _wait_release(self, row):
        deadline = time.monotonic() + 12
        while not self._stop.is_set():
            release = self._inspect_loan(row["external_task_ref"])
            if release.get("released") is True and release.get("execution_ref") == row["execution_ref"]:
                return release
            if time.monotonic() >= deadline:
                break
            self._stop.wait(1.0)
        raise self._error(self._prefix + "loan_release_unconfirmed", "终报已接收，尚未确认原任务归还工具。",
                          outcome_unknown=True)
