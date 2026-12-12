-- FR-OPS-24（ADR 0049）：遷移進度 {stage, percent, eta_at}；NULL＝沒有估計時間
ALTER TABLE environments ADD COLUMN moving_progress TEXT;
