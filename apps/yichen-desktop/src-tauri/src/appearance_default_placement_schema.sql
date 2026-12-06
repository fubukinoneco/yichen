CREATE TABLE appearance_default_placement_pending (
    scope TEXT NOT NULL,
    member TEXT NOT NULL,
    version TEXT NOT NULL,
    device TEXT NOT NULL,
    PRIMARY KEY(scope, member)
);
PRAGMA user_version=5;
