-- M7-59 個人權杖的範圍（FR-MCP-09，ADR 0046 §8）
-- 以空白分隔；NULL＝範圍功能之前建立的權杖，視為全部範圍（行為不變）
ALTER TABLE api_tokens ADD COLUMN scopes TEXT;
