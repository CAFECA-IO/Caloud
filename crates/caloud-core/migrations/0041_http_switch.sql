-- Info: (20261231 - Luphia) FR-ENV-25 Pending targets are never read by Edge.
ALTER TABLE environments ADD COLUMN switch_id TEXT;
ALTER TABLE environments ADD COLUMN candidate_ip TEXT;
ALTER TABLE environments ADD COLUMN candidate_services TEXT;
