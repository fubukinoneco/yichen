use super::{BootstrapCatalogReview, CurrentTargetReview};

// Exact source-contract admission; installation and authenticated reopen are separate gates.
pub(super) const REVIEWED_0_1_4: BootstrapCatalogReview<'static> = BootstrapCatalogReview {
    catalog_sha256: "8f94721621c54dba49321aeb207d0b5538c0f208b5d643f9f67788b7ab03895f",
    changed_sources: &[
        "s0078", "s0207", "s0208", "s0290", "s0291", "s0310", "s0311", "s0312",
        "s0313", "s0317", "s0320", "s0321", "s0323", "s0324", "s0325", "s0326",
        "s0328", "s0329",
    ],
    added_sources: &[
        "s0331", "s0334", "s0335", "s0336", "s0337", "s0338", "s0339", "s0340",
        "s0341", "s0342", "s0343", "s0344", "s0345", "s0346", "s0347", "s0348",
        "s0349", "s0350", "s0351", "s0352", "s0353", "s0354", "s0355", "s0356",
        "s0357",
    ],
    changed_leaves: &[
        ("beichen.conversation_history", "framework"),
        ("yichen.maintenance", "update-prepared"),
        ("yichen.runtime", "active-release"),
        ("yichen.runtime", "installer-backup"),
        ("yichen.runtime", "maintenance-backup-material"),
        ("yichen.runtime", "maintenance-journal"),
        ("yichen.runtime", "maintenance-pending"),
        ("yichen.runtime", "release-manifest"),
        ("yichen.runtime", "release-slots"),
        ("yichen.runtime", "root-entrypoints"),
    ],
};

pub(super) const REVIEWED_0_1_5: CurrentTargetReview<'static> = CurrentTargetReview {
    catalog_sha256: "1fbb444728c4da9b96808f69e924ee4d0797dfb1ad9ce3b1d3ad507c9e587013",
    rebound_sources: &[
        (REVIEWED_0_1_4.catalog_sha256, &["s0310", "s0311", "s0325", "s0336", "s0342", "s0348"]),
    ],
    declares_support_logs: false,
};

pub(super) const REVIEWED_0_1_6: CurrentTargetReview<'static> = CurrentTargetReview {
    catalog_sha256: "14d24b7a96dd1be84de7a77c5641e96dc5c05809da7f09db131369a2e159cf6e",
    rebound_sources: &[
        (REVIEWED_0_1_4.catalog_sha256, &["s0310", "s0311", "s0321", "s0323", "s0325", "s0336", "s0342", "s0348"]),
        (REVIEWED_0_1_5.catalog_sha256, &["s0321", "s0323", "s0336", "s0342", "s0348"]),
    ],
    declares_support_logs: false,
};

pub(super) const REVIEWED_0_1_7: CurrentTargetReview<'static> = CurrentTargetReview {
    catalog_sha256: "dbc6ce1ca527f89c3aebbe13b99e9f0fdca52fd5cbfd38d0ebc7c5fc6c07f72c",
    rebound_sources: &[
        (REVIEWED_0_1_4.catalog_sha256, &["s0212", "s0247", "s0310", "s0311", "s0321", "s0323", "s0325", "s0336", "s0342", "s0348", "s0353", "s0357"]),
        (REVIEWED_0_1_5.catalog_sha256, &["s0212", "s0247", "s0321", "s0323", "s0325", "s0336", "s0342", "s0348", "s0353", "s0357"]),
        (REVIEWED_0_1_6.catalog_sha256, &["s0212", "s0247", "s0325", "s0336", "s0342", "s0348", "s0353", "s0357"]),
    ],
    declares_support_logs: true,
};

pub(super) const REVIEWED_0_1_8_REGULAR: CurrentTargetReview<'static> = CurrentTargetReview {
    catalog_sha256: "4c14ea96454d468877218e2ebad0d59dc97bb8a4b99fb318b6d3bf76f5b3c8da",
    rebound_sources: &[
        (REVIEWED_0_1_4.catalog_sha256, &["s0212", "s0247", "s0310", "s0311", "s0321", "s0323", "s0325", "s0326", "s0336", "s0342", "s0348", "s0353", "s0357"]),
        (REVIEWED_0_1_5.catalog_sha256, &["s0212", "s0247", "s0321", "s0323", "s0325", "s0326", "s0336", "s0342", "s0348", "s0353", "s0357"]),
        (REVIEWED_0_1_6.catalog_sha256, &["s0212", "s0247", "s0323", "s0325", "s0326", "s0336", "s0342", "s0348", "s0353", "s0357"]),
        (REVIEWED_0_1_7.catalog_sha256, &["s0323", "s0326", "s0336", "s0342", "s0358", "s0359"]),
    ],
    declares_support_logs: true,
};

pub(super) const REVIEWED_0_1_8_SPECIAL: CurrentTargetReview<'static> = CurrentTargetReview {
    catalog_sha256: "a60812f7cd4c3932be8751cc1f3e4c4b3d6f3b9d32336d24577d4607b19970c3",
    rebound_sources: &[
        (REVIEWED_0_1_4.catalog_sha256, &[
            "s0212", "s0247", "s0310", "s0311", "s0321", "s0323", "s0325", "s0326", "s0334",
            "s0336", "s0337", "s0342", "s0343", "s0348", "s0351", "s0353", "s0355", "s0356", "s0357",
        ]),
    ],
    declares_support_logs: true,
};

pub(super) const BROWSER_MODULE_V2_FIRST_SWITCH_VERSION: &str = "0.1.9";
pub(super) const BROWSER_MODULE_V2_CATALOG_SHA256: &str = "0ed16eeafe064ba6c63e282b2cc7ff08df4eaee2704806710a892b3aacb41b9e";

pub(super) struct BrowserOwnerForwardReview<'a> {
    pub catalog_sha256: &'a str,
    pub postgres_matrix_sha256: &'a str,
    pub sidecar_matrix_sha256: &'a str,
}

// Independent 0.1.9 owner-forward review in docs/handoffs/ROUND2_019_UPGRADE_TARGET_REVIEW_20261115.md.
pub(super) const BROWSER_MODULE_V2_OWNER_FORWARD: Option<BrowserOwnerForwardReview<'static>> = Some(BrowserOwnerForwardReview {
    catalog_sha256: "b2e5a019a1a9c94e5bffea84246ee7fb17330a5a085c504baf961694b656bdad",
    postgres_matrix_sha256: "3c0e9ea489383ce961d8ad7fe4fe0412b01b576665c670b438cb9b3fb0e09a73",
    sidecar_matrix_sha256: "33f453ff4fd640329b135f9143c09f40c12094aeddede829d953fdfaf2bc640b",
});
