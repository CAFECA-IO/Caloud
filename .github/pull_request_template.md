### DEVELOP

- [ ] Description: 說明變更目的與做法

#### Related Issues

- Issue Number: #…
- 工作項目（docs/03）：
- 需求編號（docs/01）：

#### Checklist

- [ ] 已檢查匯入路徑、命名與程式風格（docs/08）
- [ ] 註解含類型、日期、作者與相關需求編號（NFR-QA-03）
- [ ] 已核對下列數量，並在 Additional Notes 說明新增依賴與高風險變更

| new Library | new Class / Component | new loop | new recursive | high risk | new SQL |
| --- | --- | --- | --- | --- | --- |
| 0 | 0 | 0 | 0 | 0 | 0 |

##### 文件遵循檢查表（docs/README.md）

- [ ] 實作前已閱讀相關文件；規格不清處已先修改文件
- [ ] 需求有變更 → 已更新 `docs/01-requirements.md`
- [ ] 架構／資料模型有變更 → 已更新 `docs/02-architecture.md`，重大決策已新增 ADR
- [ ] API 有變更 → 已更新 `docs/06-api-spec.md`
- [ ] UI 有變更 → 只使用 `docs/04` 的 Token 與 `docs/05` 的元件；新元件已先寫入 `docs/05`
- [ ] 安全相關（compose 政策、權限、驗證）→ 已更新 `docs/07-security.md`，並請兩位審查
- [ ] 符合 `docs/08-coding-standards.md`；程式與測試註解引用需求編號
- [ ] 已更新 `docs/03-development-plan.md` 的工作項目狀態

##### 驗證

- [ ] `cargo fmt --all --check`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] `cargo test`
- [ ] `scripts/check-docs.sh`
- [ ] UI：淺色／深色、寬度 360px、鍵盤操作（若有 UI 變更）

#### UML Diagrams

None

#### Additional Notes

請列出驗證結果、風險與其他注意事項。
