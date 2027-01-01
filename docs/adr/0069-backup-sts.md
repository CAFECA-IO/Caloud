# ADR 0069 控制面專用的 STS 短期角色

- 狀態為 Proposed
- 日期為 2027-01-01
- 需求為 FR-ENV-06

## 背景

S3 相容服務的三組固定身分不能按工作更新權限。首次 CAFECA 試辦另需要台北區限制、無長期 IAM 密鑰、明確的讀回次數和標記清理界線。

## 決策

採用 [AssumeRoleWithWebIdentity](https://docs.aws.amazon.com/STS/latest/APIReference/API_AssumeRoleWithWebIdentity.html)。由部署信任來源定期原子替換單一工作負載的 OIDC 檔。Caloud 不自行簽發身分。固定區域 `ap-east-2`，控制面以外不得變更發行者、受眾、主體、桶或同帳戶的三個角色。以 quick-xml 解析有大小上限的 STS 回應，拒絕外部實體、錯誤角色或過期身分。驗證 AWS 回傳的工作負載與角色，網路不讀環境代理或本機 AWS 設定。

每次要求 900 秒，單次 S3 逾時 90 秒並另留 120 秒。作業每次存取前核對，將過期才換發，並行只換發一次。各用途只允許一個動作。寫入限定當次前綴及 [If-None-Match](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes-enforce.html)，讀回限定當次前綴的版本讀取。清理每次限定一個鍵及 [VersionId](https://docs.aws.amazon.com/AmazonS3/latest/userguide/amazon-s3-policy-keys.html)，首次只准清理測試標記。所有臨時授權都依 [SigV4](https://docs.aws.amazon.com/IAM/latest/UserGuide/create-signed-request.html) 簽入安全權杖，不允許重送失敗的作業。

## 取捨

IAM 仍需為三個角色配置獨立最小權限與發行者條件。短期憑證在有效期內可能繼續可用，撤銷須配合儲存端。工作階段不落盤，控制面重建需重新換發。無部署信任來源就不啟用 STS。受限模式若測試結果不明，保留已用額度，待管理者核對版本和費用。
