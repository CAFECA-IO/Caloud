-- Info: (20261227 - Luphia) FR-CI-12 輸出輪替後保留估時依據，混合部署按重建計算。
ALTER TABLE deployments ADD COLUMN image_route INTEGER NOT NULL DEFAULT 0;
UPDATE deployments SET image_route=COALESCE((
 SELECT MAX(CASE WHEN line LIKE '▶ 建置 % → %' THEN 2
                 WHEN line LIKE '▶ % · 晉升已驗證映像 %' THEN 1 ELSE 0 END)
 FROM release_output WHERE run=deployments.id AND stage='build'
),0);
CREATE TRIGGER track_image_route AFTER INSERT ON release_output
 WHEN NEW.stage='build' AND (NEW.line LIKE '▶ 建置 % → %' OR NEW.line LIKE '▶ % · 晉升已驗證映像 %')
 BEGIN
 UPDATE deployments SET image_route=MAX(image_route,CASE WHEN NEW.line LIKE '▶ 建置 % → %' THEN 2 ELSE 1 END)
 WHERE id=NEW.run;
END;
CREATE INDEX verification_retry ON verifications(project,node,commit_sha,finished_at) WHERE status='passed' AND trigger!='pr';
