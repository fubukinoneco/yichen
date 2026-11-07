use std::collections::BTreeMap;

use postgres::Transaction;
use yichen_contracts::{PlanningItem, PlanningItemKind, PlanningTaskProgress, PlanningTaskStatus,
    PlanningTaskTreeGetRequest, PlanningTaskTreeGetResult};

use crate::store::{PlanningScope, field, integrity, nonnegative, storage};
use crate::{PlanningError, PlanningErrorKind};

// This CTE is deliberately non-recursive and inlinable: item/page predicates reach the
// (scope_id,task_id) keys instead of calculating the workspace forest on every read.
pub(crate) const TASK_TREE_CTES: &str = "
WITH task_projection AS (
    SELECT i.item_id AS task_id,p.child_count>0 AS task_has_children,p.effectively_archived,
        CASE WHEN p.effectively_archived THEN 0 ELSE p.total_leaf_tasks END AS total_leaf_tasks,
        CASE WHEN p.effectively_archived THEN 0 ELSE p.completed_leaf_tasks END AS completed_leaf_tasks,
        CASE WHEN p.child_count=0 THEN i.task_status
            WHEN NOT p.effectively_archived AND p.total_leaf_tasks>0 AND p.total_leaf_tasks=p.completed_leaf_tasks THEN 'completed'
            WHEN NOT p.effectively_archived AND p.completed_leaf_tasks>0 THEN 'in_progress'
            ELSE 'todo' END AS derived_task_status,
        CASE WHEN p.child_count=0 THEN COALESCE(c.completed_since_unix_ms,i.completed_at_unix_ms)
            WHEN NOT p.effectively_archived AND p.total_leaf_tasks>0 AND p.total_leaf_tasks=p.completed_leaf_tasks
                THEN COALESCE(c.completed_since_unix_ms,p.fallback_completed_at_unix_ms)
            ELSE NULL END AS derived_completed_at_unix_ms
    FROM yichen_planning.items i
    JOIN yichen_planning.task_projection p ON p.scope_id=i.scope_id AND p.task_id=i.item_id
    JOIN yichen_planning.task_completion_state c ON c.scope_id=i.scope_id AND c.task_id=i.item_id
    WHERE i.scope_id=$1 AND i.kind='task'
), tree_integrity AS (
    SELECT NOT EXISTS(SELECT 1 FROM yichen_planning.task_projection_guard
        WHERE scope_id=$1 AND dirty) AS tree_valid
)
";

pub(crate) struct TaskProjection {
    pub progress: PlanningTaskProgress,
    pub has_children: bool,
    pub effectively_archived: bool,
    pub status: PlanningTaskStatus,
    pub completed_at: Option<u64>,
}

pub(crate) fn task_projections(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
    ids: &[String],
) -> Result<BTreeMap<String, TaskProjection>, PlanningError> {
    ensure_projection_clean(tx,scope)?;
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows = tx
        .query(
            &format!(
                "{TASK_TREE_CTES}
        SELECT p.*, v.tree_valid FROM task_projection p CROSS JOIN tree_integrity v
        WHERE p.task_id=ANY($2::text[])"
            ),
            &[&scope.workspace_id(), &ids],
        )
        .map_err(storage)?;
    let mut result = BTreeMap::new();
    for row in rows {
        if !field::<bool>(&row, "tree_valid")? {
            return Err(integrity());
        }
        let task_id: String = field(&row, "task_id")?;
        let total_leaf_tasks = nonnegative(field(&row, "total_leaf_tasks")?)?;
        let completed_leaf_tasks = nonnegative(field(&row, "completed_leaf_tasks")?)?;
        if completed_leaf_tasks > total_leaf_tasks {
            return Err(integrity());
        }
        let status = match field::<String>(&row, "derived_task_status")?.as_str() {
            "todo" => PlanningTaskStatus::Todo,
            "in_progress" => PlanningTaskStatus::InProgress,
            "completed" => PlanningTaskStatus::Completed,
            _ => return Err(integrity()),
        };
        result.insert(
            task_id.clone(),
            TaskProjection {
                progress: PlanningTaskProgress {
                    task_id,
                    total_leaf_tasks,
                    completed_leaf_tasks,
                },
                has_children: field(&row, "task_has_children")?,
                effectively_archived: field(&row, "effectively_archived")?,
                status,
                completed_at: field::<Option<i64>>(&row, "derived_completed_at_unix_ms")?
                    .map(crate::store::positive)
                    .transpose()?,
            },
        );
    }
    if result.len() != ids.len() {
        return Err(integrity());
    }
    Ok(result)
}

pub(crate) fn decorate_items(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
    items: &mut [PlanningItem],
) -> Result<Vec<PlanningTaskProgress>, PlanningError> {
    let ids = items
        .iter()
        .filter(|item| item.kind == PlanningItemKind::Task)
        .map(|item| item.item_id.clone())
        .collect::<Vec<_>>();
    let projections = task_projections(tx, scope, &ids)?;
    let mut progress = Vec::with_capacity(ids.len());
    for item in items {
        if item.kind != PlanningItemKind::Task {
            continue;
        }
        let value = projections.get(&item.item_id).ok_or_else(integrity)?;
        item.task_has_children = value.has_children;
        item.effectively_archived = value.effectively_archived;
        item.task_status = Some(value.status);
        item.completed_at_unix_ms = value.completed_at;
        progress.push(value.progress.clone());
    }
    Ok(progress)
}

pub(crate) fn set_task_flags(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
    item: &mut PlanningItem,
) -> Result<(), PlanningError> {
    if item.kind != PlanningItemKind::Task {
        return Ok(());
    }
    let values = task_projections(tx, scope, std::slice::from_ref(&item.item_id))?;
    let value = values.get(&item.item_id).ok_or_else(integrity)?;
    item.task_has_children = value.has_children;
    item.effectively_archived = value.effectively_archived;
    Ok(())
}

pub(crate) fn validate_task_write(
    tx: &mut Transaction<'_>,
    scope: &PlanningScope,
    next: &PlanningItem,
    current: Option<&PlanningItem>,
) -> Result<(), PlanningError> {
    if next.kind != PlanningItemKind::Task {
        return Ok(());
    }
    if let Some(current) = current {
        if current.task_has_children
            && (next.task_status != current.task_status
                || next.completed_at_unix_ms != current.completed_at_unix_ms)
        {
            return Err(PlanningError::new(PlanningErrorKind::StateConflict));
        }
        let restoring = current.archived_at_unix_ms.is_some() && next.archived_at_unix_ms.is_none();
        if current.effectively_archived && !restoring {
            return Err(PlanningError::new(PlanningErrorKind::ItemArchived));
        }
        if !restoring && current.parent_task_id==next.parent_task_id {
            return Ok(());
        }
    }
    let Some(parent_id) = &next.parent_task_id else {
        return Ok(());
    };
    if parent_id == &next.item_id {
        return Err(PlanningError::invalid("parent_task_id"));
    }
    let parent = tx
        .query_opt(
            "SELECT kind FROM yichen_planning.items WHERE scope_id=$1 AND item_id=$2",
            &[&scope.workspace_id(), parent_id],
        )
        .map_err(storage)?
        .ok_or_else(|| PlanningError::new(PlanningErrorKind::ReferenceNotFound))?;
    if field::<String>(&parent, "kind")? != "task" {
        return Err(PlanningError::new(PlanningErrorKind::ReferenceNotFound));
    }
    let row = tx.query_one("WITH RECURSIVE ancestors AS (
        SELECT item_id,parent_task_id,archived_at_unix_ms,1 AS depth
        FROM yichen_planning.items WHERE scope_id=$1 AND item_id=$2 AND kind='task'
        UNION ALL
        SELECT p.item_id,p.parent_task_id,p.archived_at_unix_ms,a.depth+1
        FROM ancestors a CROSS JOIN LATERAL (
            SELECT item_id,parent_task_id,archived_at_unix_ms FROM yichen_planning.items
            WHERE scope_id=$1 AND item_id=a.parent_task_id AND kind='task' LIMIT 1
        ) p
        WHERE a.item_id<>$3 AND a.depth<5000
    ) SELECT COALESCE(bool_or(item_id=$3 OR depth>=5000),false) AS invalid_cycle,
        COALESCE(bool_or(archived_at_unix_ms IS NOT NULL),false) AS archived FROM ancestors",
        &[&scope.workspace_id(), parent_id, &next.item_id]).map_err(storage)?;
    if field::<bool>(&row, "invalid_cycle")? {
        return Err(PlanningError::invalid("parent_task_id"));
    }
    if field::<bool>(&row, "archived")? {
        return Err(PlanningError::new(PlanningErrorKind::ReferenceArchived));
    }
    Ok(())
}

pub(crate) fn ensure_projection_clean(tx: &mut Transaction<'_>, scope: &PlanningScope) -> Result<(), PlanningError> {
    let row = tx.query_opt("SELECT dirty FROM yichen_planning.task_projection_guard WHERE scope_id=$1",
        &[&scope.workspace_id()]).map_err(storage)?;
    if row.as_ref().map(|row| field::<bool>(row,"dirty")).transpose()?.unwrap_or(false) {
        return Err(integrity());
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct TaskRollup {
    id: String,
    parent: Option<String>,
    children: i64,
    child_total: i64,
    child_completed: i64,
    total: i64,
    completed: i64,
    archived: bool,
    effective: bool,
    completed_at: Option<i64>,
    created: i64,
}

pub(crate) fn task_rollup(tx: &mut Transaction<'_>,scope:&PlanningScope,id:&str)->Result<TaskRollup,PlanningError> {
    let row=tx.query_opt("SELECT p.*,i.parent_task_id,i.archived_at_unix_ms,i.completed_at_unix_ms,i.created_at_unix_ms
        FROM yichen_planning.task_projection p JOIN yichen_planning.items i
        ON i.scope_id=p.scope_id AND i.item_id=p.task_id WHERE p.scope_id=$1 AND p.task_id=$2 AND i.kind='task'",
        &[&scope.workspace_id(),&id]).map_err(storage)?.ok_or_else(integrity)?;
    Ok(TaskRollup { id:id.into(),parent:field(&row,"parent_task_id")?,children:field(&row,"child_count")?,
        child_total:field(&row,"child_total_leaf_tasks")?,child_completed:field(&row,"child_completed_leaf_tasks")?,
        total:field(&row,"total_leaf_tasks")?,completed:field(&row,"completed_leaf_tasks")?,
        archived:field::<Option<i64>>(&row,"archived_at_unix_ms")?.is_some(),
        effective:field(&row,"effectively_archived")?,completed_at:field(&row,"completed_at_unix_ms")?,
        created:field(&row,"created_at_unix_ms")? })
}

impl TaskRollup {
    fn recalculate(&mut self)->Result<(),PlanningError> {
        if self.children<0 || self.child_total<0 || self.child_completed<0 || self.child_completed>self.child_total {
            return Err(integrity());
        }
        (self.total,self.completed)=if self.archived { (0,0) } else if self.children==0 {
            if self.child_total!=0 || self.child_completed!=0 { return Err(integrity()); }
            (1,i64::from(self.completed_at.is_some()))
        } else { (self.child_total,self.child_completed) };
        Ok(())
    }
}

fn save_rollup(tx:&mut Transaction<'_>,scope:&PlanningScope,value:&TaskRollup,now:i64)->Result<(),PlanningError> {
    tx.execute("INSERT INTO yichen_planning.task_projection(scope_id,task_id,child_count,child_total_leaf_tasks,
        child_completed_leaf_tasks,total_leaf_tasks,completed_leaf_tasks,effectively_archived,fallback_completed_at_unix_ms)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8,NULL)
        ON CONFLICT(scope_id,task_id) DO UPDATE SET child_count=$3,child_total_leaf_tasks=$4,
        child_completed_leaf_tasks=$5,total_leaf_tasks=$6,completed_leaf_tasks=$7,effectively_archived=$8,
        fallback_completed_at_unix_ms=NULL",
        &[&scope.workspace_id(),&value.id,&value.children,&value.child_total,&value.child_completed,
            &value.total,&value.completed,&value.effective]).map_err(storage)?;
    let clock=(!value.effective && value.total>0 && value.total==value.completed).then_some(now.max(value.created));
    tx.execute("INSERT INTO yichen_planning.task_completion_state(scope_id,task_id,fingerprint,completed_since_unix_ms)
        VALUES($1,$2,'projection-v7',$3) ON CONFLICT(scope_id,task_id) DO UPDATE
        SET fingerprint='projection-v7',completed_since_unix_ms=$3",
        &[&scope.workspace_id(),&value.id,&clock]).map_err(storage)?;
    Ok(())
}

// Child sums remain local even beneath an archived ancestor. This permits restoration
// without recalculating leaves, and keeps ordinary single-leaf writes independent of width.
fn propagate_delta(tx:&mut Transaction<'_>,scope:&PlanningScope,mut parent:Option<String>,
    mut total:i64,mut completed:i64,mut children:i64,mut fact_changed:bool,now:i64)->Result<(),PlanningError> {
    let mut visited=std::collections::BTreeSet::new();
    while let Some(id)=parent {
        if !visited.insert(id.clone()) || visited.len()>5000 { return Err(integrity()); }
        let mut value=task_rollup(tx,scope,&id)?;
        let old_total=value.total;
        let old_completed=value.completed;
        let old_children=value.children;
        value.children=value.children.checked_add(children).ok_or_else(integrity)?;
        value.child_total=value.child_total.checked_add(total).ok_or_else(integrity)?;
        value.child_completed=value.child_completed.checked_add(completed).ok_or_else(integrity)?;
        value.recalculate()?;
        // Deleting an already archived branch changes no active fingerprint unless the
        // parent becomes a leaf. All other active structure/status changes reset continuity.
        fact_changed=(fact_changed || (old_children==0)!=(value.children==0)) && !value.archived;
        total=value.total-old_total;
        completed=value.completed-old_completed;
        if fact_changed {
            save_rollup(tx,scope,&value,now)?;
        } else {
            // Preserve the clock when only invisible archived child bookkeeping changed.
            tx.execute("UPDATE yichen_planning.task_projection SET child_count=$3,child_total_leaf_tasks=$4,
                child_completed_leaf_tasks=$5,total_leaf_tasks=$6,completed_leaf_tasks=$7 WHERE scope_id=$1 AND task_id=$2",
                &[&scope.workspace_id(),&value.id,&value.children,&value.child_total,&value.child_completed,&value.total,&value.completed]).map_err(storage)?;
        }
        parent=value.parent;
        children=0;
        if total==0 && completed==0 && !fact_changed { break; }
    }
    Ok(())
}

pub(crate) fn synchronize_task_change(tx:&mut Transaction<'_>,scope:&PlanningScope,
    before:Option<&TaskRollup>,next:Option<&PlanningItem>,now:u64)->Result<(),PlanningError> {
    let now=crate::store::signed(now)?;
    if let Some(item)=next {
        let mut value=before.cloned().unwrap_or(TaskRollup { id:item.item_id.clone(),parent:None,children:0,
            child_total:0,child_completed:0,total:0,completed:0,archived:false,effective:false,completed_at:None,
            created:crate::store::signed(item.created_at_unix_ms)? });
        value.parent=item.parent_task_id.clone();
        value.archived=item.archived_at_unix_ms.is_some();
        value.completed_at=item.completed_at_unix_ms.map(crate::store::signed).transpose()?;
        let changed=before.is_none_or(|old| old.parent!=value.parent || old.archived!=value.archived || old.completed_at!=value.completed_at);
        if changed {
            value.effective=value.archived || if let Some(parent)=&value.parent { task_rollup(tx,scope,parent)?.effective } else { false };
            value.recalculate()?;
            save_rollup(tx,scope,&value,now)?;
            if before.is_some_and(|old|old.parent==value.parent) {
                let old=before.ok_or_else(integrity)?;
                propagate_delta(tx,scope,value.parent.clone(),value.total-old.total,value.completed-old.completed,0,true,now)?;
            } else {
                if let Some(old)=before {
                    propagate_delta(tx,scope,old.parent.clone(),-old.total,-old.completed,-1,!old.archived,now)?;
                }
                propagate_delta(tx,scope,value.parent.clone(),value.total,value.completed,1,!value.archived,now)?;
            }
            if before.is_some_and(|old|old.effective!=value.effective) {
                // Archive/restore touches this branch only. Descendants whose effective
                // state is unchanged retain their clocks (including explicitly archived subtrees).
                tx.execute("WITH RECURSIVE branch AS (
                    SELECT i.item_id,$3::boolean AS effective FROM yichen_planning.items i WHERE i.scope_id=$1 AND i.item_id=$2 AND i.kind='task'
                    UNION ALL SELECT c.item_id,p.effective OR c.archived_at_unix_ms IS NOT NULL
                    FROM branch p JOIN yichen_planning.items c ON c.scope_id=$1 AND c.parent_task_id=p.item_id AND c.kind='task'
                ), changed AS (
                    UPDATE yichen_planning.task_projection p SET effectively_archived=b.effective,fallback_completed_at_unix_ms=NULL
                    FROM branch b WHERE p.scope_id=$1 AND p.task_id=b.item_id AND p.effectively_archived IS DISTINCT FROM b.effective
                    RETURNING p.task_id,p.effectively_archived,p.total_leaf_tasks,p.completed_leaf_tasks
                ) UPDATE yichen_planning.task_completion_state c SET fingerprint='projection-v7',completed_since_unix_ms=
                    CASE WHEN NOT p.effectively_archived AND p.total_leaf_tasks>0 AND p.total_leaf_tasks=p.completed_leaf_tasks
                        THEN GREATEST($4,i.created_at_unix_ms) ELSE NULL END
                    FROM changed p,yichen_planning.items i WHERE c.scope_id=$1 AND c.task_id=p.task_id
                        AND i.scope_id=$1 AND i.item_id=p.task_id",
                    &[&scope.workspace_id(),&value.id,&value.effective,&now]).map_err(storage)?;
            }
        }
    } else if let Some(old)=before {
        propagate_delta(tx,scope,old.parent.clone(),-old.total,-old.completed,-1,!old.archived,now)?;
    } else { return Err(integrity()); }
    tx.execute("UPDATE yichen_planning.task_projection_guard SET dirty=false WHERE scope_id=$1",&[&scope.workspace_id()]).map_err(storage)?;
    Ok(())
}

const TREE_READ_ROOT_SQL: &str = "WITH RECURSIVE ancestors AS (
    SELECT item_id,parent_task_id,1 AS depth FROM yichen_planning.items
    WHERE scope_id=$1 AND item_id=$2 AND kind='task'
    UNION ALL SELECT p.item_id,p.parent_task_id,a.depth+1
    FROM ancestors a CROSS JOIN LATERAL (
        SELECT item_id,parent_task_id FROM yichen_planning.items
        WHERE scope_id=$1 AND item_id=a.parent_task_id AND kind='task' LIMIT 1
    ) p WHERE a.depth < 5000
) SELECT item_id FROM ancestors WHERE parent_task_id IS NULL";

const TREE_READ_STRUCTURE_SQL: &str = "WITH RECURSIVE branch AS (
    SELECT item_id,parent_task_id,1 AS depth FROM yichen_planning.items
    WHERE scope_id=$1 AND item_id=$2 AND kind='task' AND parent_task_id IS NULL
    UNION ALL SELECT c.item_id,c.parent_task_id,p.depth+1
    FROM branch p CROSS JOIN LATERAL (
        SELECT item_id,parent_task_id FROM yichen_planning.items
        WHERE scope_id=$1 AND parent_task_id=p.item_id AND kind='task' LIMIT 5001
    ) c WHERE p.depth < 5001
) SELECT item_id,parent_task_id,depth FROM branch LIMIT 5001";

const TREE_READ_ITEMS_SQL: &str = "SELECT i.* FROM yichen_planning.items i
    WHERE i.scope_id=$1 AND i.kind='task' AND i.item_id=ANY($2::text[]) ORDER BY i.item_id";

#[derive(Clone, Debug)]
struct TreeReadNode {
    id: String,
    parent: Option<String>,
    depth: i32,
}

#[derive(Debug)]
struct TreeReadLink {
    parent: Option<String>,
    depth: i32,
}

#[derive(Debug)]
struct TreeReadStructure {
    root: String,
    links: BTreeMap<String, TreeReadLink>,
}

impl TreeReadStructure {
    fn new(root: String, requested: &str, nodes: Vec<TreeReadNode>) -> Result<Self, PlanningError> {
        if nodes.len() > 5000 {
            return Err(PlanningError::invalid("task_tree.maximum_items"));
        }
        let mut links = BTreeMap::new();
        for node in nodes {
            if !(1..=5000).contains(&node.depth)
                || links.insert(node.id, TreeReadLink { parent: node.parent, depth: node.depth }).is_some()
            {
                return Err(integrity());
            }
        }
        let root_link = links.get(&root).ok_or_else(integrity)?;
        if root_link.parent.is_some() || root_link.depth != 1 || !links.contains_key(requested) {
            return Err(integrity());
        }
        for (id, link) in &links {
            if id == &root { continue; }
            let parent = link.parent.as_ref().ok_or_else(integrity)?;
            let parent_link = links.get(parent).ok_or_else(integrity)?;
            if parent == id || parent_link.depth.checked_add(1) != Some(link.depth) {
                return Err(integrity());
            }
        }
        // Strictly decreasing positive parent depths and the sole depth-1 root
        // prove connectivity; the final iterative walk also checks full coverage.
        Ok(Self { root, links })
    }

    fn order_items(self, items: Vec<PlanningItem>) -> Result<Vec<PlanningItem>, PlanningError> {
        if items.len() != self.links.len() { return Err(integrity()); }
        let mut positions = BTreeMap::new();
        for (index, item) in items.iter().enumerate() {
            let link = self.links.get(&item.item_id).ok_or_else(integrity)?;
            if item.kind != PlanningItemKind::Task || item.parent_task_id != link.parent
                || positions.insert(item.item_id.as_str(), index).is_some()
            {
                return Err(integrity());
            }
        }
        let root = *positions.get(self.root.as_str()).ok_or_else(integrity)?;
        let mut children = vec![Vec::new(); items.len()];
        // The input stream is ordered by the database's item_id collation. Each
        // parent's insertion order reproduces old path ordering without paths.
        for (index, item) in items.iter().enumerate() {
            if let Some(parent) = &item.parent_task_id {
                let parent = *positions.get(parent.as_str()).ok_or_else(integrity)?;
                children[parent].push(index);
            }
        }
        drop(positions);
        let mut retained: Vec<_> = items.into_iter().map(Some).collect();
        let mut pending = vec![root];
        let mut ordered = Vec::with_capacity(retained.len());
        while let Some(index) = pending.pop() {
            let item = retained[index].take().ok_or_else(integrity)?;
            pending.extend(children[index].iter().rev().copied());
            ordered.push(item);
        }
        if ordered.len() != self.links.len() { return Err(integrity()); }
        Ok(ordered)
    }
}

impl crate::PostgresPlanningService {
    pub fn task_tree_get(
        &self,
        scope: &PlanningScope,
        request: PlanningTaskTreeGetRequest,
    ) -> Result<PlanningTaskTreeGetResult, PlanningError> {
        request.validate()?;
        let mut client = self.client()?;
        let mut tx = crate::store::read_transaction(&mut client)?;
        ensure_projection_clean(&mut tx,scope)?;
        let cursor = crate::store::change_cursor(&mut tx, scope)?;
        let root = tx.query_opt(TREE_READ_ROOT_SQL,
            &[&scope.workspace_id(),&request.task_id]).map_err(storage)?
            .ok_or_else(|| PlanningError::new(PlanningErrorKind::NotFound))?;
        let root_task_id: String = field(&root,"item_id")?;
        let rows = tx.query(TREE_READ_STRUCTURE_SQL,
            &[&scope.workspace_id(),&root_task_id]).map_err(storage)?;
        if rows.len() > 5000 { return Err(PlanningError::invalid("task_tree.maximum_items")); }
        let nodes = rows.iter().map(|row| Ok(TreeReadNode {
            id: field(row, "item_id")?, parent: field(row, "parent_task_id")?, depth: field(row, "depth")?,
        })).collect::<Result<Vec<_>, PlanningError>>()?;
        let structure = TreeReadStructure::new(root_task_id.clone(), &request.task_id, nodes)?;
        let ids: Vec<_> = structure.links.keys().cloned().collect();
        let rows = tx.query(TREE_READ_ITEMS_SQL, &[&scope.workspace_id(), &ids]).map_err(storage)?;
        let items = rows.iter().map(crate::store::row_item).collect::<Result<Vec<_>,_>>()?;
        let mut items = structure.order_items(items)?;
        let task_progress = decorate_items(&mut tx,scope,&mut items)?;
        tx.commit().map_err(storage)?;
        Ok(PlanningTaskTreeGetResult { root_task_id,items,task_progress,change_cursor:cursor })
    }
}

#[cfg(test)]
mod read_tests {
    use super::*;

    fn node(id: &str, parent: Option<&str>, depth: i32) -> TreeReadNode {
        TreeReadNode { id: id.into(), parent: parent.map(str::to_owned), depth }
    }

    fn item(id: &str, parent: Option<&str>) -> PlanningItem {
        PlanningItem {
            item_id: id.into(), kind: PlanningItemKind::Task, title: format!("title-{id}"),
            body: format!("complete body-{id}"), notes: format!("complete notes-{id}"), schedule: None,
            task_status: Some(PlanningTaskStatus::Todo), parent_task_id: parent.map(str::to_owned),
            task_date: Some("2026-10-16".into()), task_has_children: false, effectively_archived: false,
            completed_at_unix_ms: None, archived_at_unix_ms: None, created_at_unix_ms: 1,
            updated_at_unix_ms: 2, revision: 3,
        }
    }

    #[test]
    fn task_tree_read_root_and_structure_sql_use_only_bounded_parameterized_scalar_walks() {
        for sql in [TREE_READ_ROOT_SQL, TREE_READ_STRUCTURE_SQL] {
            assert!(sql.contains("CROSS JOIN LATERAL"));
            assert!(!sql.contains("ARRAY") && !sql.contains("path") && !sql.contains("ORDER BY"));
            assert!(!sql.contains("SELECT i.*") && !sql.contains("SELECT c.*"));
            assert!(sql.contains("scope_id=$1") && sql.contains("kind='task'"));
        }
        assert!(TREE_READ_ROOT_SQL.contains("item_id=a.parent_task_id") && TREE_READ_ROOT_SQL.contains("LIMIT 1"));
        assert!(TREE_READ_ROOT_SQL.contains("a.depth < 5000") && TREE_READ_ROOT_SQL.ends_with("WHERE parent_task_id IS NULL"));
        assert!(TREE_READ_STRUCTURE_SQL.contains("parent_task_id=p.item_id") && TREE_READ_STRUCTURE_SQL.contains("p.depth < 5001"));
        assert_eq!(TREE_READ_STRUCTURE_SQL.matches("LIMIT 5001").count(), 2);
        assert!(TREE_READ_ITEMS_SQL.contains("SELECT i.*") && TREE_READ_ITEMS_SQL.contains("i.item_id=ANY($2::text[])"));
        assert!(TREE_READ_ITEMS_SQL.ends_with("ORDER BY i.item_id"));
    }

    #[test]
    fn task_tree_read_single_root_preserves_every_full_item_field() {
        let structure = TreeReadStructure::new("root".into(), "root", vec![node("root", None, 1)]).unwrap();
        let mut original = item("root", None);
        original.archived_at_unix_ms = Some(3);
        original.effectively_archived = true;
        let ordered = structure.order_items(vec![original.clone()]).unwrap();
        assert_eq!(ordered, [original]);
    }

    #[test]
    fn task_tree_read_preorder_preserves_database_child_order_instead_of_rust_order() {
        let nodes = vec![node("root",None,1), node("b",Some("root"),2), node("A",Some("root"),2),
            node("c-child",Some("b"),3), node("z-child",Some("A"),3)];
        let structure = TreeReadStructure::new("root".into(), "z-child", nodes).unwrap();
        let database_order = vec![item("z-child",Some("A")), item("b",Some("root")), item("A",Some("root")),
            item("c-child",Some("b")), item("root",None)];
        let ordered = structure.order_items(database_order).unwrap();
        assert_eq!(ordered.iter().map(|item| item.item_id.as_str()).collect::<Vec<_>>(),
            ["root","b","c-child","A","z-child"]);
    }

    #[test]
    fn task_tree_read_lexical_sibling_subtrees_keep_parent_before_extensions() {
        let nodes = vec![node("root",None,1), node("child-1",Some("root"),2), node("child-10",Some("root"),2),
            node("child-2",Some("root"),2), node("nested",Some("child-1"),3)];
        let structure = TreeReadStructure::new("root".into(), "child-10", nodes).unwrap();
        let ordered = structure.order_items(vec![item("child-1",Some("root")), item("child-10",Some("root")),
            item("child-2",Some("root")), item("nested",Some("child-1")), item("root",None)]).unwrap();
        assert_eq!(ordered.iter().map(|item| item.item_id.as_str()).collect::<Vec<_>>(),
            ["root","child-1","nested","child-10","child-2"]);
    }

    #[test]
    fn task_tree_read_exact_depth_5000_is_iterative_and_complete() {
        let nodes = (1..=5000).map(|depth| TreeReadNode { id: format!("deep-{depth}"),
            parent: (depth>1).then(|| format!("deep-{}",depth-1)), depth }).collect();
        let structure = TreeReadStructure::new("deep-1".into(), "deep-5000", nodes).unwrap();
        let items = (1..=5000).rev().map(|depth| item(&format!("deep-{depth}"),
            (depth>1).then(|| format!("deep-{}",depth-1)).as_deref())).collect();
        let ordered = structure.order_items(items).unwrap();
        assert_eq!(ordered.len(), 5000);
        for (index, item) in ordered.iter().enumerate() {
            assert_eq!(item.item_id, format!("deep-{}",index+1));
            assert_eq!(item.body, format!("complete body-deep-{}",index+1));
            assert_eq!(item.notes, format!("complete notes-deep-{}",index+1));
            assert_eq!(item.revision, 3);
        }
    }

    #[test]
    fn task_tree_read_5001_sentinel_retains_original_overflow_error_without_partial_success() {
        let nodes = (1..=5001).map(|depth| TreeReadNode { id: format!("deep-{depth}"),
            parent: (depth>1).then(|| format!("deep-{}",depth-1)), depth }).collect();
        let error = TreeReadStructure::new("deep-1".into(), "deep-5001", nodes).unwrap_err();
        assert_eq!(error.kind(), PlanningErrorKind::InvalidRequest);
        assert_eq!(error.field(), Some("task_tree.maximum_items"));
    }

    #[test]
    fn task_tree_read_duplicate_orphan_cycle_self_link_bad_depth_and_missing_request_fail_closed() {
        let valid = vec![node("root",None,1), node("child",Some("root"),2)];
        let invalid = vec![
            vec![],
            vec![node("root",None,1),node("root",None,1)],
            vec![node("root",Some("child"),1),node("child",Some("root"),2)],
            vec![node("root",None,2)],
            vec![node("root",None,1),node("child",None,1)],
            vec![node("root",None,1),node("child",Some("absent"),2)],
            vec![node("root",None,1),node("child",Some("child"),2)],
            vec![node("root",None,1),node("child",Some("root"),3)],
            vec![node("root",None,1),node("child",Some("root"),0)],
            vec![node("root",None,1),node("child",Some("root"),5001)],
            vec![node("root",None,1),node("a",Some("b"),2),node("b",Some("a"),3)],
        ];
        for nodes in invalid {
            assert_eq!(TreeReadStructure::new("root".into(),"root",nodes).unwrap_err().kind(), PlanningErrorKind::StorageIntegrity);
        }
        assert_eq!(TreeReadStructure::new("root".into(),"absent",valid).unwrap_err().kind(), PlanningErrorKind::StorageIntegrity);
    }

    #[test]
    fn task_tree_read_full_items_require_exact_id_set_kind_and_snapshot_parent_links() {
        let nodes = vec![node("root",None,1),node("child",Some("root"),2)];
        let valid = vec![item("root",None),item("child",Some("root"))];
        let mut wrong_kind = valid.clone(); wrong_kind[1].kind = PlanningItemKind::Event;
        let mut wrong_parent = valid.clone(); wrong_parent[1].parent_task_id = None;
        for items in [vec![], vec![item("root",None)], vec![item("root",None),item("root",None)],
            vec![item("root",None),item("other",Some("root"))], wrong_kind, wrong_parent]
        {
            let structure = TreeReadStructure::new("root".into(),"child",nodes.clone()).unwrap();
            assert_eq!(structure.order_items(items).unwrap_err().kind(), PlanningErrorKind::StorageIntegrity);
        }
    }
}
