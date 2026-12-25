-- Info: (20261225 - Luphia) FR-OPS-40 版本或環境異動後須重新授權。
CREATE TABLE project_recovery (
 project TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
 owner TEXT NOT NULL, env TEXT NOT NULL, revision TEXT NOT NULL,
 service TEXT NOT NULL, enabled INTEGER NOT NULL, state TEXT NOT NULL,
 attempted INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX audit_by_target_time ON audit_log(target,at);

CREATE TRIGGER revoke_service_recovery AFTER UPDATE OF running_commit,public_service,node ON environments
WHEN NEW.kind='production' AND (OLD.running_commit IS NOT NEW.running_commit OR OLD.public_service IS NOT NEW.public_service OR OLD.node IS NOT NEW.node)
BEGIN
 UPDATE project_recovery SET enabled=0,state='off' WHERE project=NEW.project;
END;
CREATE TRIGGER revoke_owner_recovery AFTER UPDATE OF owner ON projects
WHEN OLD.owner IS NOT NEW.owner
BEGIN
 UPDATE project_recovery SET enabled=0,state='off' WHERE project=NEW.id;
END;
