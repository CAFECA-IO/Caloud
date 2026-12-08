-- 固定 IP 池第二階段（FR-OPS-17，ADR 0037 §5）
-- apps.bind_ips：最近一次成功部署套用的專屬 IP（逗號分隔），用來判斷分配是否已生效
ALTER TABLE apps ADD COLUMN bind_ips TEXT NOT NULL DEFAULT '';
-- 取得專屬 IP 的平臺子網域在 Cloudflare 上的 A／AAAA 記錄狀態：none | pending | ok | error
ALTER TABLE ip_assignments ADD COLUMN dns_status TEXT NOT NULL DEFAULT 'none';
ALTER TABLE ip_assignments ADD COLUMN dns_error TEXT;
