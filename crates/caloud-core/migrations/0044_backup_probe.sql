-- Info: (20270101 - Luphia) FR-ENV-06 首輪標記物件測試在任何遠端要求前預扣，結果不明時不可重試。
CREATE TABLE backup_probes (
    source_pin TEXT NOT NULL PRIMARY KEY,
    target_pin TEXT NOT NULL,
    marker TEXT NOT NULL UNIQUE,
    reserved_at INTEGER NOT NULL
);
