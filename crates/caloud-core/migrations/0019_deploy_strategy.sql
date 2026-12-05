-- ADR 0031：藍綠發布
ALTER TABLE projects ADD COLUMN deploy_strategy TEXT NOT NULL DEFAULT 'auto';
ALTER TABLE deployments ADD COLUMN strategy TEXT;
ALTER TABLE deployments ADD COLUMN strategy_reason TEXT;
