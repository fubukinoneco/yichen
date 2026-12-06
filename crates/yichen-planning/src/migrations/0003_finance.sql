CREATE TABLE yichen_planning.finance_settings (
    scope_id text PRIMARY KEY REFERENCES yichen_planning.scope_state(scope_id),
    data jsonb NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0)
);

CREATE TABLE yichen_planning.finance_records (
    scope_id text NOT NULL REFERENCES yichen_planning.scope_state(scope_id),
    record_id text NOT NULL,
    data jsonb NOT NULL,
    entry_date text NOT NULL,
    direction text NOT NULL CHECK (direction IN ('expense', 'income')),
    category text,
    effective_currency text NOT NULL CHECK (effective_currency ~ '^[A-Z]{3}$'),
    effective_amount numeric(38, 4) NOT NULL CHECK (effective_amount > 0),
    purchase_id text,
    archived boolean NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    PRIMARY KEY (scope_id, record_id)
);
CREATE INDEX planning_finance_records_date ON yichen_planning.finance_records(scope_id, entry_date, record_id);
CREATE INDEX planning_finance_records_summary ON yichen_planning.finance_records(scope_id, entry_date, effective_currency, category) WHERE NOT archived;
CREATE UNIQUE INDEX planning_finance_purchase_single_active_record ON yichen_planning.finance_records(scope_id, purchase_id) WHERE purchase_id IS NOT NULL AND NOT archived;

CREATE TABLE yichen_planning.finance_budgets (
    scope_id text NOT NULL REFERENCES yichen_planning.scope_state(scope_id),
    budget_id text NOT NULL,
    data jsonb NOT NULL,
    period_start_date text NOT NULL,
    period_end_date text NOT NULL CHECK (period_end_date > period_start_date),
    category text,
    currency text NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    archived boolean NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    PRIMARY KEY (scope_id, budget_id)
);
CREATE INDEX planning_finance_budgets_period ON yichen_planning.finance_budgets(scope_id, period_start_date, period_end_date, budget_id);

CREATE TABLE yichen_planning.finance_purchases (
    scope_id text NOT NULL REFERENCES yichen_planning.scope_state(scope_id),
    purchase_id text NOT NULL,
    data jsonb NOT NULL,
    planned_date text,
    category text,
    effective_currency text NOT NULL CHECK (effective_currency ~ '^[A-Z]{3}$'),
    effective_amount numeric(38, 4) NOT NULL CHECK (effective_amount > 0),
    settled_record_id text,
    archived boolean NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    PRIMARY KEY (scope_id, purchase_id),
    FOREIGN KEY (scope_id, settled_record_id) REFERENCES yichen_planning.finance_records(scope_id, record_id)
);
ALTER TABLE yichen_planning.finance_records ADD FOREIGN KEY (scope_id, purchase_id) REFERENCES yichen_planning.finance_purchases(scope_id, purchase_id) DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX planning_finance_purchases_date ON yichen_planning.finance_purchases(scope_id, planned_date, purchase_id);
CREATE INDEX planning_finance_purchases_summary ON yichen_planning.finance_purchases(scope_id, planned_date, effective_currency, category) WHERE NOT archived AND settled_record_id IS NULL;
