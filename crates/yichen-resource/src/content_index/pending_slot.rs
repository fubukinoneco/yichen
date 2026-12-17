use super::*;

pub struct PendingDelivery<'a> {
    pub item_id: &'a str,
    pub execution_ref: &'a str,
    pub raw: &'a str,
}

pub struct PendingReplacement<'a> {
    pub item_id: &'a str,
    pub previous_execution_ref: &'a str,
    pub execution_ref: &'a str,
    pub raw: &'a str,
}

impl ContentIndexStore {
    /// One package has one Task and one pending-state commit. A failure after
    /// staging a document must not expose an incomplete subset of its rows.
    pub fn receive_group(
        &self,
        credential_path: &Path,
        resource_id: u64,
        expected_credential_revision: u64,
        deliveries: &[PendingDelivery<'_>],
    ) -> Result<()> {
        if deliveries.is_empty() {
            return Err(ContentIndexError::InvalidTable);
        }
        let _lock = lock(credential_path)?;
        let mut package = self.read_package(credential_path, resource_id)?;
        if package.revision() != expected_credential_revision {
            return Err(ContentIndexError::CredentialChanged);
        }
        let mut items = BTreeSet::new();
        let mut executions = BTreeSet::new();
        let mut prepared = Vec::new();
        for row in deliveries {
            package.require_item(row.item_id)?;
            if row.execution_ref.is_empty()
                || !items.insert(row.item_id)
                || !executions.insert(row.execution_ref)
            {
                return Err(ContentIndexError::InvalidTable);
            }
            match package.delivery_target(&delivery_id(row.execution_ref)) {
                Some(item) if item == row.item_id => continue,
                Some(_) => return Err(ContentIndexError::CandidateChanged),
                None if package.pending(row.item_id).is_some() => {
                    return Err(ContentIndexError::PendingCandidate);
                }
                None => {
                    let (values, documents) = Delivery::decode(row.raw)?;
                    prepared.push((row, values, documents));
                }
            }
        }
        if prepared.is_empty() {
            return Ok(());
        }
        if prepared.len() != deliveries.len() {
            return Err(ContentIndexError::CandidateChanged);
        }
        for (row, values, documents) in prepared {
            package.stage_pending(row.item_id, row.execution_ref, values, documents)?;
        }
        package.save_local()
    }

    /// Only the original host may deliver its verified terminal report here.
    /// All rows are replaced together, without publishing a credential.
    pub fn replace_pending_group(
        &self,
        credential_path: &Path,
        resource_id: u64,
        expected_credential_revision: u64,
        replacements: &[PendingReplacement<'_>],
    ) -> Result<()> {
        if replacements.is_empty() {
            return Err(ContentIndexError::InvalidTable);
        }
        let _lock = lock(credential_path)?;
        let mut package = self.read_package(credential_path, resource_id)?;
        if package.revision() != expected_credential_revision {
            return Err(ContentIndexError::CredentialChanged);
        }

        let mut items = BTreeSet::new();
        let mut deliveries = BTreeSet::new();
        let mut replayed = 0;
        for row in replacements {
            package.require_item(row.item_id)?;
            if row.previous_execution_ref.is_empty()
                || row.execution_ref.is_empty()
                || row.previous_execution_ref == row.execution_ref
                || !items.insert(row.item_id)
                || !deliveries.insert(row.execution_ref)
            {
                return Err(ContentIndexError::InvalidTable);
            }
            if let Some(target) = package.delivery_target(&delivery_id(row.execution_ref)) {
                if target != row.item_id
                    || package
                        .local
                        .handled
                        .get(&delivery_id(row.previous_execution_ref))
                        .is_none_or(|item| item != row.item_id)
                {
                    return Err(ContentIndexError::CandidateChanged);
                }
                replayed += 1;
            }
        }
        if replayed != 0 {
            return if replayed == replacements.len() {
                Ok(())
            } else {
                Err(ContentIndexError::CandidateChanged)
            };
        }

        // Reject the whole roster before creating files if any prior delivery,
        // item slot or result table is invalid. A stale draft can be refreshed
        // against this revision, but can never adopt a different item's slot.
        let prepared = replacements
            .iter()
            .map(|row| {
                let item = row.item_id;
                let old = package
                    .pending(item)
                    .filter(|old| old.execution_ref == row.previous_execution_ref)
                    .ok_or(ContentIndexError::CandidateChanged)?;
                let published = package.published.rows.get(item);
                let slot = old.slot;
                if slot == 0
                    || published.is_some_and(|row| row.slot != slot)
                    || package
                        .published
                        .rows
                        .iter()
                        .any(|(key, row)| key != item && row.slot == slot)
                    || package
                        .local
                        .pending
                        .iter()
                        .any(|(key, row)| key != item && row.slot == slot)
                    || package.delivery_target(&delivery_id(row.previous_execution_ref))
                        != Some(item)
                {
                    return Err(ContentIndexError::CandidateChanged);
                }
                if search_directory(package.root(), &slot_ref(slot))?.is_none() {
                    return Err(ContentIndexError::MaterialUnavailable);
                }
                let (values, documents) = Delivery::decode(row.raw)?;
                let row_revision = published.map_or(0, |row| row.revision);
                let previous_bucket = published
                    .into_iter()
                    .flat_map(|row| row.buckets.iter().copied())
                    .chain(old.bucket)
                    .max()
                    .unwrap_or(0);
                // Delivery is not a refresh. Keep known loose references,
                // but leave discovery and removal to explicit refresh().
                let loose: BTreeMap<_, _> = package
                    .references(item)
                    .iter()
                    .chain(&old.references)
                    .filter(|reference| reference_in_scope(&reference.relative_ref, slot, &[]))
                    .map(|reference| (reference.relative_ref.clone(), reference.clone()))
                    .collect();
                Ok((
                    row,
                    slot,
                    row_revision,
                    previous_bucket,
                    values,
                    documents,
                    loose,
                ))
            })
            .collect::<Result<Vec<_>>>()?;

        // New files go into exclusive, unregistered buckets. Until the one
        // atomic save, readers still see the old references and values. After a
        // failed save any unregistered files stay invisible, as for receive().
        for (row, slot, row_revision, previous_bucket, mut values, documents, mut references) in
            prepared
        {
            let (bucket, generated) = super::shared_snapshots::write_delivery(
                package.root(),
                slot,
                previous_bucket,
                &mut values,
                documents,
                &package.snapshot_references(),
            )?;
            references.extend(
                generated
                    .into_iter()
                    .map(|reference| (reference.relative_ref.clone(), reference)),
            );
            package.local.pending.insert(
                row.item_id.to_owned(),
                Pending {
                    execution_ref: row.execution_ref.to_owned(),
                    credential_revision: expected_credential_revision,
                    row_revision,
                    slot,
                    bucket,
                    values,
                    references: references.into_values().collect(),
                },
            );
            package.local.handled.insert(
                delivery_id(row.previous_execution_ref),
                row.item_id.to_owned(),
            );
        }
        package.save_local()
    }
}
