# 记忆系统设计（v2）

> 2026-12-25 定稿。面向维护者与贡献者，说明长期记忆的存储契约、索引布局、检索流水线、并发与自愈边界。产品可见行为见 [记忆管理系统](../memory-management.md)；界面契约见 [UI 约束规范](./ui-constraints.md) 与 [工作台设计系统](./workbench-design-system.md)。

## 1. 目标与不变量

记忆系统（v2）彻底移除了 SQLite、Tantivy 与 HNSW，改为 **Markdown 卡片为唯一权威数据源，进程内 mmap 侧车与内存 Overlay 加速检索**。架构不可违背的不变量：

1. **磁盘 Markdown 即权威**：每张记忆是一个 `.md` 文件。写入 fsync 即持久；删除 `.index/` 不丢任何记忆。
2. **索引纯派生**：`.index/` 下全部内容都可丢弃，损坏或缺失时回退内存索引工作，后台自愈重建。
3. **热路径零锁、零全表重建**：检索只触碰不可变侧车 mmap 视图与 `ArcSwap` Overlay，不取写锁、不克隆正文。
4. **外部编辑可见**：用编辑器直接改 `.md` 后，常驻进程与命令行都能在秒级（实测 800ms）搜到新内容；判别依据是内容哈希，不信任 `updated_at_ms`。
5. **前缀稳定**：注入上下文的个人记忆快照按确定性顺序输出，同内容同字节序列，不破坏 Provider Prompt Cache。
6. **旧库静默退场**：不再读写 `data/memory/` 下任何旧版文件，也不自动迁移或删除它们。

## 2. 目录布局与作用域

```text
<axon_root>/
├── memory/                          Personal 库（个人；namespace personal:<owner>）
│   ├── cards/<kind>/*.md            权威卡片
│   ├── .index/                      派生索引（见 §4）
│   ├── .trash/                      回收站（forget 移入，30 天可恢复）
│   └── .gitignore
├── workspace-memory/                Axon 主目录桶（workspace:axon-home）
└── data/
    ├── memory-quality/observations.jsonl   质量观测（逐轮追加，替代旧 SQLite 表）
    ├── memory-metrics/samples-*.jsonl      检索与缓存采样（axon-cli 采集）
    └── control.sqlite3                     运行态控制面（只读用于发现已注册工作区）

<工作区根>/.axon/memory/             某个仓库的 Workspace 库（workspace:<hash16>）
```

- **个人库**：`<axon_root>/memory`。`axon_root` 默认 `~/.axon`；显式 `--config` 落在 `~/.axon` 外时取配置所在目录。
- **工作区库归桶**：从当前目录向上找 Git 主工作区根（`git rev-parse --git-common-dir`），所有子目录、分支与 worktree 共用 `<主根>/.axon/memory`；非 Git 目录取该目录本身。命名空间为 `workspace:` + 标准化路径 SHA-256 前 8 字节 hex（`scope.rs` 的 `workspace_namespace_for_root`），**不含 branch**。
- **Axon 主目录桶**：在 `~/.axon` 内写入的工作区卡（experience / knowledge / procedure）固定归入 `~/.axon/workspace-memory`，命名空间 `workspace:axon-home`，不降级成个人记忆。
- **全局别名**：`memory-scope:local` 是个人库的兼容别名，检索时匹配 Personal 作用域。
- **跨进程发现**：`axon-memory/src/registry_catalog.rs` 只读 `data/control.sqlite3` 的 `workspaces.workspace_root`，让 CLI、daemon 与其它会话能立即挂载其它进程写入的工作区库。

## 3. 卡片数据契约

### 3.1 文件格式

卡片是带 YAML frontmatter 的 Markdown（UTF-8 无 BOM，LF 换行）。`card/codec.rs` 的 `parse_card_markdown` / `serialize_card_markdown` 是唯一编解码入口：

- 首行必须顶格 `---`，首个顶格 `---` 闭合 frontmatter；frontmatter 上限 **64 KiB**，整文件上限 **512 KiB**，写入正文上限 **64,000 字符**。
- frontmatter 字段：`card_id`（u64 十进制串）、`uri`、`title`、`summary`、`trigger_cue`、`kind`、`tags`、`archived`、`palace_anchor`、`depends_on`、`confidence_bp`、`importance_bp`、`supersedes`、`superseded_by`、`namespace_ref`、`workspace_root`、`user_ref`、`source_origin`、`source_session`、`created_at_ms`、`updated_at_ms`。
- 正文：可选 `# 标题`、`summary`、`## 触发场景`、`## 证据`（兼容 `## Evidence`）、`## 补充正文`（兼容 `## 正文` / `## Body` 且保留自定义 `## ` 段落）；嵌入向量状态写入 HTML 注释 `<!-- embedding-status: ... -->`（运行期更新仅保留内存状态，不重写 `.md`）。
- 类型与作用域：`profile` / `preference` 属 Personal；`experience` / `knowledge` / `procedure` 属 Workspace。
- URI：个人卡 `mem://p/note-<后缀>`；工作区卡 `mem://w/<ns前8位>/note-<后缀>`。
- **损坏容错**：外部编辑留下半截 frontmatter 时不覆盖上一版有效内存表，文件解析诊断进入 `CardDiagnostic`，`axon memory doctor` 可见。

### 3.2 生命周期

`active` → `archived`（可逆）→ `superseded`（被替代，保留历史不参与召回）→ `forget`（移入 `.trash/`，30 天）→ 永久删除。原地修订保持同一 `card_id` 与 URI；替代更新生成新卡并把旧卡标 `superseded`。

## 4. 侧车索引布局（`.index/`）

```text
.index/
├── CURRENT                        指针：`gen-<hash> <wal_offset>`
├── write.lock                     跨进程写锁
├── compaction.lock                跨进程压实锁
├── stats-wal.jsonl                活跃度增量日志（只追加）
└── gen-<hash>/                    一代不可变侧车快照
    ├── meta.bin        (AMET)     CardHotMeta[] + 命名空间池
    ├── paths.bin       (APTH)     RowPathMeta[] + URI 池
    ├── stats.bin       (ASTS)     CardStats[] 基线
    ├── inverted.bin    (AINV)     倒排：词元 -> posting（row/tf/trigger_tf）
    ├── bitmaps.bin     (ABMP)     标签位图与活跃位图
    ├── l1_texts.bin    (AL1T)     L1 摘要文本池 + 偏移表
    ├── vectors_sq8.bin (ASQ8)     量化向量（SQ8）
    ├── vectors_f16.bin (AF16)     f16 向量回退
    ├── csr_offsets.bin (ACSO)     CSR 图谱偏移
    ├── csr_edges.bin   (ACSE)     CompactEdge[] 图谱边
    └── manifest.json              各段尺寸与 xxh3_64 校验清单
```

### 4.1 二进制契约（`axon-memory-mmap/src/layout.rs`）

- 共享 **64 字节小端文件头**：`magic[4]`、`format_version`（当前 `1`）、`record_count`、`item_stride`、`header_bytes`（固定 64）、`reserved[40]`。
- POD 结构尺寸编译期断言：`CardHotMeta` 16B、`CardStats` 32B、`RowPathMeta` 40B、`CompactEdge` 8B。
- `CardHotMeta.flags`：`ARCHIVED=1<<0`、`SUPERSEDED=1<<1`、`PALACE_ANCHOR=1<<2`、`HAS_MEDIA=1<<3`、`HAS_VECTOR=1<<4`。
- `CardStats`：`last_active_ms`、`content_xxh3`（摘要与正文内容哈希，内容未变才继承旧统计）、`access_count`、`cited_count`、`useful_count`、`fail_count`。
- `CompactEdge`：`target: u32`、`edge_type: u8`（0=DependsOn、1=Supersedes、2=DerivedFrom、3=CausedBy、4=Related）、`weight_q8: u8`。

### 4.2 生成与发布（`retrieval/sidecar_build.rs` + `sidecar_publish.rs`）

1. 在 `.index/staging-<id>` 生成全部 `.bin` 与 `manifest.json`（保留 `model_fingerprint`，同指纹且 `content_xxh3` 未变时继承上一代向量与统计）。
2. 逐文件 `sync_all`，随后原子替换目标 `gen-<hash>` 目录并更新 `CURRENT`。
3. 打开代际快照（`sidecar_snapshot_loader.rs`）时校验每个文件的长度与 `xxh3_64`、魔数、版本、偏移边界；任何一项不符即判定该代际损坏。
4. `vectors_sq8.bin` 使用对称量化（`axon-memory-simd` 的 `quantize_sym_i8` / `topk_sq8_words`），`vectors_f16.bin` 保存半精度回退；向量距离内核按 CPU 分派 AVX2 / NEON / 标量。

## 5. 写入、更新与并发

### 5.1 写入路径

1. 校验草稿（`summary` / `evidence` 非空、kind 与 scope 匹配、标签上限）。
2. 分配 `card_id`（u64）与 URI，生成 `relative_path = cards/<kind>/<slug>-<hash>.md`。
3. **原子写**（`storage/fs_atomic.rs`）：同目录写 `.<name>.tmp-<pid>-<seq>` → `sync_all()` → `rename` 覆盖目标。
4. 更新内存 `CardTableSnapshot` 并 bump revision；`reconcile_overlay_locked` 按内容哈希对齐 Overlay。
5. 压实（compact）在后台或有界触发；未压实前由 Overlay 覆盖视图服务检索。

### 5.2 跨进程互斥

- 写锁 `.index/write.lock`、压实锁 `.index/compaction.lock` 均通过 Rust 标准 `File::lock` / `File::unlock` 实现 RAII 跨进程排他（`FileWriteLock`）。
- 外部编辑同步用增量文件签名 `FileStamp { mtime_ns, len }` 做 diff（`library_refresh.rs`）；读路径 `refresh_from_disk(force=false)` 只投递后台任务，不阻塞。
- **内容判等**：`reconcile_overlay_locked` 对侧车行用 `CardStats.content_xxh3`，对 Overlay 行用 `card_content_hash` 比较。外部编辑器只改正文、不改 `updated_at_ms` 时，旧 Overlay 快照不会被复用（2026-12-25 修复，回归测试 `sidecar_index_properties.rs::external_edit_with_unchanged_updated_at_invalidates_overlay_and_sidecar`）。

### 5.3 并发实测基线

- 5 并发写进程 × 15 张卡 = 75 卡：0 错误，0.55s。
- 6 并发 HTTP 客户端（180 搜 / 180 列 / 60 详情 / 36 写）：0 错误，0.32s。
- 4 并发会话 × 4 轮 `run`：全部 exit 0；跨会话历史前缀重合率 0.9999。
- 自动化测试：`sidecar_concurrency_tests.rs`、`cross_process_concurrency.rs`、`sidecar_index_properties.rs`（5000 卡 × 1000 查询，写入/归档/删除/压实交错与 `.index` 全删自愈）。

## 6. 七步混合检索流水线（`retrieval/pipeline.rs`）

进入 `search_sidecar` 前先做两次快速守卫：`ensure_sidecar_fresh_for_search()`（每 2s 最多探测一次 `CURRENT`，缺索引 3s 宽限期后后台重建）与 `reconcile_overlay_if_needed_fast()`（`(table_revision, sidecar_epoch)` 组合键不变时一次原子读直接返回）。

| 步骤 | 内容 |
| --- | --- |
| 1 | 位字预过滤 + Overlay 差集扣除（u64 位运算屏蔽已删/已归档/被替代行，避免 RoaringBitmap 分配） |
| 2 | 关键词路：倒排 BM25（`k1=1.2`, `b=0.75`）+ trigger 加分；base 与 overlay 按 `(score desc, id asc)` 归并 |
| 3 | 向量路：SQ8 / f16 向量点积 TopK（`axon-memory-simd` 自动分派） |
| 4 | 融合打分：`fused_score = (text + vector + trig) * (0.7 + 0.3 * clamp(decay, 0.4, 1.0))`，同时刻时间衰减 |
| 5 | CSR 图谱扩散：取 Top5 非 Overlay 命中作种子，沿 `depends_on` 等边扩 1~2 跳、最多补 8 个未入池目标（`edge_type=1` 的 Supersedes 边不扩散；`bonus = seed_score * 0.15 * weight_q8/255`；二跳种子衰减 0.75） |
| 6 | 排序稳定化：`fused desc` → `updated_at_ms desc` → `card_id asc` |
| 7 | 截断或 Token 背包：`max_tokens` 存在时取候选池前 200，先保底第一张放得下的 `palace_anchor` 卡，再按分数序贪心装箱（`retrieval/knapsack.rs`，L1 文本口径 `[kind] title\nsummary`，与 `l1_texts.bin` 同源），严格不超预算；否则按 `limit` 截断 |

作用域过滤（`scope_matches_str`）：`memory-scope:local` 只放行 Personal；指定 namespace 时要求相等；可选 `user_ref` 通过 `user_ref_hash` 比对。检索输入还能按 `kinds`、`time_range` 收窄。

### 6.1 向量与降级

- `[memory.embedding] enabled = true` 时 `retrievalMode=hybrid`；关闭或 provider 不可用时 `retrievalMode=text_fallback`，关键词路独立可用。
- 查询时可附带图片引用（多模态 embedding），向量存储位于代际侧车或 `MemoryVectorStore`。

### 6.2 前缀稳定性

`load_personal_memory_snapshot` / `personal_snapshot_lines`（`read/mod.rs`、`hub_search.rs`）按 `(table_revision, palace_revision)` 内存缓存，活跃卡按 `memory_kind ASC` → `created_at_ms ASC` → `card_id ASC` 追加稳定排序，确保新增卡片不平移既有 Prompt Cache 前缀行。`StartupSnapshotFreeze`（上限 256，LRU）与 `StartupSnapshotCache`（上限 32，LRU）支撑多会话高并发高命中率。

## 7. 治理、反思与淘汰

- **时间衰减**（`aging/decay.rs`）：`profile`/`preference` 半衰期约 365 天，`knowledge`/`procedure` 约 180 天，`experience` 约 60 天；普通卡温和下限 0.50，`palace_anchor` 锚点卡下限 0.85 且永不自动归档。
- **活跃度 WAL**（`storage/stats_wal.rs`）：命中/引用/成功/失败事件只追加到 `.index/stats-wal.jsonl`，不反复改写卡文件；读路径经 `ArcSwap` 无锁读取，写路径持有跨进程 `stats-wal` 文件锁并同步真实 EOF；压实提交顺序固定为先原子切换 `CURRENT` 指向 `gen-<id> <consumed_wal>`，再裁剪已合并前缀并把 `CURRENT` 水位归零。
- **整理与清理**（`axon memory consolidate` / `POST /api/v1/memory/consolidate`）：清理超过 30 天的 `.trash/` 文件，并对极低活性卡执行 `should_archive` 自动归档（可恢复），同时强制压实侧车并回补待生成向量。Daemon 启动时同步注册已知工作区并回补待生成向量，之后每 6 小时自动执行一次非阻塞维护。
- **反思写入链路**：`run_post_run_reflection` → `run_reflection_apply.rs` → `AgentMemoryWriteRuntime` → `memory_tool_write.rs` 的 `MemoryHub::shared_for_config(...)` → `MemoryHub.write_card_for_scope(...)`；候选带证据验证与配额准入，`MemoryAction::Archive` 走 `archive_card`。`memory_autonomy.rs` 的自主治理同样经 `axon_memory` 新库完成。
- **质量观测**：每轮追加 `data/memory-quality/observations.jsonl`（`storage/quality_log.rs`，字段含 `cacheReadInputTokens`、`reflectionAttempts`、`reflectionYields` 等），`axon memory quality` 聚合评估。
- **工具契约**：`builtin.memory_search`（召回）、`builtin.memory_write`（写入）、`builtin.memory_read`（L2 全文）经 `memory_tool_dispatcher.rs` 进入同一新库实现；参数契约见 [内置工具契约](../tool-schema.md)。

## 8. 自愈、诊断与降级

| 故障 | 行为 |
| --- | --- |
| `.index/` 整个被删或损坏 | 检索绝不报错：先回退 Overlay / 内存索引正常召回；`CURRENT` 缺失满 3 秒触发后台压实重建，`CURRENT` 数秒内重现 |
| 侧车文件哈希/边界校验失败 | 代际被判损坏，`doctor` 报告 `sidecarsBroken`；`--repair` 或后台自愈重建 |
| `.md` 半截写入 | 保留上一版有效卡继续召回，diagnostic 记录解析错误；修好后自动恢复 |
| 多进程同时写入 | `.index/write.lock` 串行化关键段；写入本身原子 rename |
| 向量服务不可用 | `retrievalMode` 降级为 `text_fallback`，关键词路照常工作 |

诊断命令：`axon memory doctor [--repair]` 输出 `diagnostics`、`sidecarsChecked`、`sidecarsBroken`、`needsRepair` 等；`axon memory stats` 给出活跃/归档/替代计数与 `memoryDir`。

## 9. 旧版存储退场

旧引擎文件 **不再读写**：`~/.axon/data/memory/` 下的 `memory.db`、`memory.db-wal`、`memory.db-shm`、`hnsw.idx`、`tantivy/`，以及可选的 `raw_memories.md`、`turn_summaries/`、`rollout_summaries/`、`extensions/`。

- 升级**不会自动迁移**旧库内容，也不会自动删除这些文件；确认新版正常后由用户自行清理（见 [记忆管理系统 §8](../memory-management.md)）。
- 代码层已零引用（非测试源码无旧表名与旧路径拼接）；`axon-memory` 已完全移除 `rusqlite` 依赖，工作区发现通过 `workspaces.json` 与宿主调用 `register_workspace_roots` 完成。
- 新版保留并使用：`data/memory-quality/`（质量观测）与 `data/memory-metrics/`（检索采样），清理旧目录时不得误删。

## 10. 性能与验收基线

### 10.1 检索延迟（P99，未绑核）

| 环境 | 5000 卡 | 291 卡 |
| --- | --- | --- |
| Linux 12 核（WSL2，不绑核） | 0.438 / 0.506 / 0.441 ms | 0.099 / 0.083 / 0.119 ms |
| Windows i5-13500H（4P+8E，不绑核） | 1.470 / 1.552 / 1.419 ms | 0.154 ms（P 核） |
| Windows 绑 P 核 | 0.567 ms | 未跑 |

### 10.2 门禁与测试

- `cargo clippy --all-targets -D warnings`、`cargo fmt --check`、`check-architecture.py`、`check-docs.py`、UI 契约与构建检查。
- `axon-memory`：lib 单测 + `sidecar_index_properties` + `sidecar_concurrency_tests` + `cross_process_concurrency` + `sidecar_bench`。
- 10 个 crate 全量 `cargo test --no-fail-fast` 通过（隔离运行根，不设 `AXON_RUNTIME_ROOT`）。
- 真机验收：`axon memory write/search/list/inspect/doctor`、外部改卡 800ms 命中、删 `.index` 自愈、桌面与移动端记忆管理页 CDP 截图核验。

## 11. 代码地图

| 模块 | 职责 |
| --- | --- |
| `crates/axon-memory/src/card/{types,codec}.rs` | 卡片领域结构与 Markdown 编解码、上限与容错 |
| `crates/axon-memory/src/scope.rs` | 目录归桶、worktree 归并、namespace 计算 |
| `crates/axon-memory/src/library*.rs` | `LibraryRuntime`：读写、快照、外部同步、锁与压实 |
| `crates/axon-memory/src/retrieval/` | 侧车构建/发布/加载、七步 pipeline、Token 背包 |
| `crates/axon-memory/src/storage/` | 原子写与跨进程锁、watcher、stats WAL、质量日志 |
| `crates/axon-memory/src/{hub,hub_search,read,library_query}.rs` | `MemoryHub` / 编排器、多作用域、快照行与时间轴 |
| `crates/axon-memory/src/{aging,index,embedding}/` | 衰减、分词与倒排辅助、向量 provider 与存储 |
| `crates/axon-memory-mmap/src/layout.rs` | 侧车二进制布局契约与安全切片 |
| `crates/axon-memory-simd/src/` | AVX2 / NEON / 标量向量距离与 SQ8 TopK |
| `crates/axon-cli/src/memory_commands/` | `axon memory` 全部子命令与管理面适配 |
| `crates/axon-agent-runtime/src/memory/` | 内置工具派发、写入/反思/治理适配 |
