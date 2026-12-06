from __future__ import annotations

from ..contracts import RunId
from ..formal_task_scheduling import FormalTaskReference, FormalTaskSchedulingState
from ..xingshi_graph.sqlite_database import SQLiteDatabase


class SQLiteFormalTaskSchedulingRepository:
    def __init__(self, database: SQLiteDatabase) -> None:
        self._database = database

    def record_request(self, parent_run_id: RunId, task: FormalTaskReference) -> None:
        with self._database.transaction() as connection:
            connection.execute(
                """
                INSERT OR IGNORE INTO formal_task_scheduling_requests(
                    parent_run_id, formal_run_id, job_id
                ) VALUES (?, ?, ?)
                """,
                (parent_run_id, task.formal_run_id, task.job_id),
            )

    def record_admission(self, run_id: RunId, task: FormalTaskReference) -> None:
        with self._database.transaction() as connection:
            prior = connection.execute(
                """
                SELECT formal_run_id, job_id FROM formal_task_scheduling_admissions
                WHERE run_id = ?
                """,
                (run_id,),
            ).fetchone()
            if prior is not None:
                if (prior["formal_run_id"], prior["job_id"]) != (
                    task.formal_run_id,
                    task.job_id,
                ):
                    raise ValueError(
                        "formal scheduling admission conflicts with its run"
                    )
                return
            connection.execute(
                """
                INSERT INTO formal_task_scheduling_admissions(
                    run_id, formal_run_id, job_id
                ) VALUES (?, ?, ?)
                """,
                (run_id, task.formal_run_id, task.job_id),
            )

    def load(self, run_id: RunId) -> FormalTaskSchedulingState:
        with self._database.transaction() as connection:
            requests = connection.execute(
                """
                SELECT formal_run_id, job_id FROM formal_task_scheduling_requests
                WHERE parent_run_id = ?
                """,
                (run_id,),
            ).fetchall()
            admission = connection.execute(
                """
                SELECT formal_run_id, job_id FROM formal_task_scheduling_admissions
                WHERE run_id = ?
                """,
                (run_id,),
            ).fetchone()
        return FormalTaskSchedulingState(
            requested_tasks=frozenset(
                FormalTaskReference(row["formal_run_id"], row["job_id"])
                for row in requests
            ),
            admitted_task=(
                FormalTaskReference(admission["formal_run_id"], admission["job_id"])
                if admission is not None
                else None
            ),
        )
