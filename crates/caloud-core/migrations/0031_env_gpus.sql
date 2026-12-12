-- ADR 0047：GPU 服務分到的卡 [{service, index, memory_mb}]
ALTER TABLE environments ADD COLUMN gpus TEXT NOT NULL DEFAULT '[]';
