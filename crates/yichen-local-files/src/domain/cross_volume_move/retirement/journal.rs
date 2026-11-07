use super::*;

impl PostgresLocalFileStore {
    pub(super) fn reserve_cache_retirement(&self, plan: &CacheRetirement) -> Result<(), FileError> {
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        operation_namespace_lock(&mut tx, &plan.actor)?;
        let row=tx.query_one("SELECT operation_id,preparation_state,preparation_completed,descriptor_json,staging_json,retirement_effect_id FROM yichen_local_files.staging WHERE actor_binding=$1 AND staging_id=$2 FOR UPDATE",&[&plan.actor,&plan.staging]).map_err(db)?;
        if row.get::<_, Option<String>>(0).as_deref() != Some(&plan.staging_operation)
            || row.get::<_, Option<String>>(1).as_deref() != Some("bound")
            || row.get::<_, bool>(2)
            || row.get::<_, Option<Value>>(3) != Some(json!(plan.descriptor))
            || row.get::<_, Option<Value>>(4).is_none()
            || row.get::<_, Option<String>>(5).is_some()
        {
            return Err(FileError::Conflict);
        }
        for operation in std::iter::once(&plan.operation)
            .chain(plan.entries.iter().map(|entry| &entry.operation))
        {
            if tx.query_opt("SELECT 1 FROM yichen_local_files.effects WHERE actor_binding=$1 AND operation_id=$2 UNION ALL SELECT 1 FROM yichen_local_files.directory_effect_items WHERE actor_binding=$1 AND phase_operation_id=$2 UNION ALL SELECT 1 FROM yichen_local_files.staging WHERE actor_binding=$1 AND (operation_id=$2 OR retirement_effect_id=$2) LIMIT 1",&[&plan.actor,operation]).map_err(db)?.is_some(){return Err(FileError::Conflict)}
        }
        tx.execute("UPDATE yichen_local_files.staging SET preparation_state='retired',retirement_effect_id=$3,retirement_intent_json=$4,retired_at=$5,lifecycle_revision=lifecycle_revision+1 WHERE actor_binding=$1 AND staging_id=$2",&[&plan.actor,&plan.staging,&plan.operation,&plan.payload(),&(unix_ms_now()as i64)]).map_err(db)?;
        tx.execute(
            "INSERT INTO yichen_local_files.directory_effects VALUES($1,$2,$3,$4,'planning')",
            &[&plan.actor, &plan.operation, &plan.digest()?, &json!(plan)],
        )
        .map_err(db)?;
        for (index, entry) in plan.entries.iter().enumerate() {
            tx.execute("INSERT INTO yichen_local_files.directory_effect_items(actor_binding,operation_id,ordinal,item_json,phase,phase_operation_id) VALUES($1,$2,$3,$4,'planned',$5)",&[&plan.actor,&plan.operation,&(index as i32),&json!(entry),&entry.operation]).map_err(db)?;
        }
        tx.commit().map_err(|_| FileError::IntakeUncertain)
    }
    pub(in crate::domain) fn check_reserved_cache_phase(
        tx: &mut Transaction<'_>,
        intent: &StoredIntent,
    ) -> Result<(), FileError> {
        let rows=tx.query("SELECT d.manifest_json,d.manifest_digest,i.ordinal,i.item_json FROM yichen_local_files.directory_effects d JOIN yichen_local_files.directory_effect_items i USING(actor_binding,operation_id) WHERE i.actor_binding=$1 AND i.phase_operation_id=$2 AND d.manifest_json->>'kind'='cross_volume_move_staging_retirement'",&[&intent.actor_binding,&intent.operation_id]).map_err(db)?;
        if rows.len() > 1 {
            return Err(FileError::StorageIntegrity);
        }
        if let Some(row) = rows.first() {
            let plan: CacheRetirement =
                serde_json::from_value(row.get(0)).map_err(|_| FileError::StorageIntegrity)?;
            plan.validate()?;
            let index =
                usize::try_from(row.get::<_, i32>(2)).map_err(|_| FileError::StorageIntegrity)?;
            if index >= plan.entries.len()
                || plan.digest()? != row.get::<_, String>(1)
                || json!(plan.entries[index]) != row.get::<_, Value>(3)
                || plan.child(index)?.payload != intent.payload
                || plan.actor != intent.actor_binding
            {
                return Err(FileError::Conflict);
            }
        } else if intent.payload.get("move_cache_retirement").is_some() {
            return Err(FileError::Conflict);
        }
        Ok(())
    }
}
