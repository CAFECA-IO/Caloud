-- Info: (20261220 - Luphia) FR-OPS-39 監控資料與部署輸出隨專案生命週期清除
CREATE TABLE project_samples (
 project TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
 at INTEGER NOT NULL, env TEXT NOT NULL, revision TEXT, ok INTEGER NOT NULL,
 health TEXT NOT NULL, streak INTEGER NOT NULL, down INTEGER NOT NULL,
 traffic TEXT NOT NULL, stats TEXT, PRIMARY KEY(project,at)
);
CREATE INDEX samples_expiry ON project_samples(at);
CREATE TABLE release_output (
 run TEXT NOT NULL REFERENCES deployments(id) ON DELETE CASCADE,
 id INTEGER NOT NULL, stage TEXT NOT NULL, line TEXT NOT NULL, at INTEGER NOT NULL,
 PRIMARY KEY(run,id)
);
CREATE TRIGGER archive_deploy_line AFTER INSERT ON deploy_logs BEGIN
 INSERT INTO release_output(run,id,stage,line,at)
 SELECT id,NEW.id,NEW.stage,NEW.line,NEW.at FROM deployments
 WHERE env=NEW.env AND status='in_progress' ORDER BY created_at DESC,rowid DESC LIMIT 1;
 DELETE FROM release_output WHERE run=(SELECT id FROM deployments WHERE env=NEW.env ORDER BY created_at DESC,rowid DESC LIMIT 1)
 AND id <= (SELECT id FROM release_output WHERE run=(SELECT id FROM deployments WHERE env=NEW.env ORDER BY created_at DESC,rowid DESC LIMIT 1)
 ORDER BY id DESC LIMIT 1 OFFSET 500);
END;
CREATE TRIGGER expire_release_output AFTER INSERT ON deployments BEGIN
 DELETE FROM release_output WHERE run IN (SELECT id FROM deployments WHERE project=NEW.project ORDER BY created_at DESC,rowid DESC LIMIT -1 OFFSET 20);
END;
ALTER TABLE deployments ADD COLUMN phase_times TEXT NOT NULL DEFAULT '{}';
CREATE TRIGGER track_release_start AFTER INSERT ON deployments WHEN NEW.status='in_progress' BEGIN
 UPDATE deployments SET phase_times=json_object('fetch',NEW.created_at) WHERE id=NEW.id;
END;
CREATE TRIGGER track_release_phase AFTER UPDATE OF stage ON environments
 WHEN NEW.stage IN ('fetch','build','release','start','health') AND NEW.stage IS NOT OLD.stage
 BEGIN
 UPDATE deployments SET phase_times=json_set(phase_times,'$.'||NEW.stage,NEW.updated_at)
 WHERE env=NEW.subdomain AND status='in_progress';
END;
