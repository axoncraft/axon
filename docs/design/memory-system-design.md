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
- frontmatter 字段：`card_id`（u64 十进制串）、`uri`、`title`、`summary`、`trigger_cue`、`anti_pattern`、`kind`、`tags`、`archived`、`palace_anchor`、`depends_on`、`derived_from`、`caused_by`、`confidence_bp`、`importance_bp`、`supersedes`、`superseded_by`、`namespace_ref`、`workspace_root`、`user_ref`、`source_origin`、`source_session`、`created_at_ms`、`updated_at_ms`。
- 正文：可选 `# 标题`、`summary`、`## 触发场景`、`## 反模式`、`## 证据`（兼容 `## Evidence`）、`## 补充正文`（兼容 `## 正文` / `## Body` 且保留自定义 `## ` 段落）；嵌入向量状态写入 HTML 注释 `<!-- embedding-status: ... -->`（运行期更新仅保留内存状态，不重写 `.md`）。`anti_pattern` 规范化后最长 120 字，同时进入 `card_content_hash`。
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
└── gen-<hash>/                    一代不可变侧车快照
    ├── meta.bin        (AMET)     CardHotMeta[] + 时间戳 + 文档长度
    ├── paths.bin       (APTH)     RowPathMeta[] + URI 池
    ├── stats.bin       (ASTS)     CardStats[] 基线（40B）
    ├── inverted.bin    (AINV)     倒排：词元 -> posting（row/tf/trigger_tf）
    ├── bitmaps.bin     (ABMP)     标签位图与活跃位图
    ├── l1_texts.bin    (AL1T)     L1 摘要文本池 + 偏移表
    ├── vectors_sq8.bin (ASQ8)     量化向量（SQ8）
    ├── vectors_f16.bin (AF16)     f16 向量回退
    ├── f16_norms.bin   (AF1N)     预计算 f16 向量 L2 范数平方
    ├── csr_offsets.bin (ACSO)     CSR 正向出边偏移
    ├── csr_edges.bin   (ACSE)     CompactEdge[] 正向出边
    ├── csr_in_offsets.bin (ACSI)  CSR 反向入边偏移
    ├── csr_in_edges.bin   (ACIE)  CompactEdge[] 反向入边
    └── manifest.json              各段尺寸与 xxh3_64 校验清单

telemetry/                         可随库保留的代谢遥测（删除 .index/ 不丢失）
├── stats-wal.jsonl                活跃度与反馈带符号增量日志（只追加）
└── stats-snapshot.json            已合并统计基线与 WAL 水位

media/YYYY-MM/                     内容寻址多模态媒体存储（<sha256_16>.<ext>）
```

### 4.1 二进制契约（`axon-memory-mmap/src/layout.rs`）

- 共享 **64 字节小端文件头**：`magic[4]`、`format_version`（当前 `2`）、`record_count`、`item_stride`、`header_bytes`（固定 64）、`reserved[40]`。
- POD 结构尺寸编译期断言：`CardHotMeta` 16B、`CardStats` 40B、`RowPathMeta` 40B、`CompactEdge` 8B。
- `CardHotMeta.flags`：`ARCHIVED=1<<0`、`SUPERSEDED=1<<1`、`PALACE_ANCHOR=1<<2`、`HAS_MEDIA=1<<3`、`HAS_VECTOR=1<<4`。
- `CardStats`：`last_active_ms`、`content_xxh3`（摘要与正文内容哈希，内容未变才继承旧统计）、`access_count`、`cited_count`、`useful_count`、`fail_count`、`confidence_offset_bp`、`importance_offset_bp`、`unreferenced_streak`。
- `CompactEdge`：`target: u32`、`edge_type: u8`（0=DependsOn、1=Supersedes、2=DerivedFrom、3=CausedBy、4=Related）、`weight_q8: u8`。

### 4.2 生成与发布（`retrieval/sidecar_build.rs` + `sidecar_publish.rs`）

1. 在 `.index/staging-<id>` 生成全部 `.bin` 与 `manifest.json`（保留 `model_fingerprint`，同指纹且 `content_xxh3` 未变时继承上一代向量与统计）。
2. 逐文件 `sync_all`，随后原子替换目标 `gen-<hash>` 目录并更新 `CURRENT`。
3. 热路径打开代际快照（`IndexSnapshot::open`）时以零拷贝 `mmap` 映射所有 `.bin` 并校验魔数、版本、文件尺寸与切片边界；`verify_sidecar` / `open_verified` 额外执行全量 `xxh3_64` 哈希校验。
4. `vectors_sq8.bin` 使用对称量化（`axon-memory-simd` 的 `quantize_sym_i8` / `topk_sq8_words`），`vectors_f16.bin` 保存半精度回退；向量距离内核按 CPU 分派 AVX2 / NEON / 标量。

## 5. 写入、更新与并发

### 5.1 写入路径

1. 校验草稿（`summary` / `evidence` 非空、kind 与 scope 匹配、标签上限、`anti_pattern` 截断到 120 字）。Agent 工具入口 `builtin.memory_write` 另有多道写入闸门：`summary` 超过 160 token 直接拒写（`MEMORY_SUMMARY_MAX_TOKENS`，与召回摘要压缩同源）；`title`、`trigger_cue` 必填，缺失时由 `memory_tool_write.rs::make_draft` 按 summary 首句与 title+tags 回填；写前对同 namespace、同 kind 活跃卡做标题+标签+摘要 token 集合 Jaccard 查重（`library_similar.rs`），`>= 0.85` 拒写并提示改用 `supersedes_memory_ids` 或 `revise_in_place`，`0.60–0.85` 正常写入并在回执 `similarExisting` 返回最相似卡（摘要完全相同时走既有合并，不拦）；另检查同 namespace、同 kind 活跃卡的 `anti_pattern` 词元覆盖（`find_anti_pattern_conflict`：新卡标题+摘要与反模式共享词元 `>= 4` 且覆盖度 `>= 0.60` 拒写，错误含 `antiPatternBp`、`memoryId`、`uri`；带 `supersedes_memory_ids` 或 `revise_in_place` 时跳过该预检）。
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
| 2 | 关键词路：倒排 BM25（`k1=1.2`, `b=0.75`）+ trigger 加分；`anti_pattern` 以权重 1.5 编入 `card_token_maps` 词元表与 `card_doc_text` 文档文本；base 与 overlay 按 `(score desc, id asc)` 归并 |
| 3 | 向量路：SQ8 / f16 向量点积 TopK（`axon-memory-simd` 自动分派） |
| 4 | 融合打分（`pipeline_types.rs::fused_score`）：`fused = 0.45 * lex + 0.45 * vec + 0.10 * gov`（无向量时 `0.85 * lex + 0.15 * gov`）；`lex = min(text/(text+4) + 0.15[trigger 命中], 1)`；`gov = decayed_score_bp * feedback_mult`，`feedback_mult = clamp(1 + 0.06*min(success,10) + 0.04*min(cited,10) - 0.14*min(fail,6), 0.45, 1.35)` |
| 5 | CSR 图谱扩散：取 Top5 非 Overlay 命中作种子，沿 `depends_on` 等边扩 1~2 跳、最多补 8 个未入池目标（`edge_type=1` 的 Supersedes 边不扩散；`bonus = seed_score * 0.15 * weight_q8/255`；二跳种子衰减 0.75） |
| 6 | 排序稳定化：`fused desc` → `updated_at_ms desc` → `card_id asc` |
| 7 | 截断或 Token 背包：自动召回在装箱前把超过 160 token 的存量摘要按字符边界就地压缩（`compact_recall_summary`，只在内存副本生效，不写盘），再把候选池前 200 按 L1 token 装箱：先保底第一张放得下的 `palace_anchor` 卡，其余按分数序贪心装入剩余预算（`retrieval/knapsack.rs`，L1 文本口径 `[kind] title\nsummary`，与 `l1_texts.bin` 同源），严格不超预算；否则按 `limit` 截断 |

作用域过滤（`scope_matches_str`）：`memory-scope:local` 只放行 Personal；指定 namespace 时要求相等；可选 `user_ref` 通过 `user_ref_hash` 比对。检索输入还能按 `kinds`、`time_range` 收窄。

### 6.1 向量与降级

- `[memory.embedding] enabled = true` 时 `retrievalMode=hybrid`；关闭或 provider 不可用时 `retrievalMode=text_fallback`，关键词路独立可用。
- 查询时可附带图片引用（多模态 embedding），向量存储位于代际侧车或 `MemoryVectorStore`。
- 自动召回（`run_commands/run_memory_recall.rs`）默认 token 预算 1024（`AUTO_RECALL_MAX_TOKENS`），把预算与摘要压缩统计写入 `data/memory-metrics/samples-*.jsonl`：`budgetTokens`、`budgetUsedTokens`、`candidateCount`、`droppedByBudget`、`compactedCount`、`savedTokens`；`builtin.memory_search` 传入 `max_tokens` 时走同一背包器（不压缩摘要）。
- 多模态 embedding 请求体校验支持 `text` / `image_url` / `video_url` 三类内容（`embedding/multimodal.rs`，`dashscope` / `volcengine-ark-multimodal` / `openai-multimodal` 协议，OpenAI 协议拒视频）；自动召回当前只从会话附件提取图片引用（`first_attachment_image_ref`），不抽取音频与视频帧。

### 6.2 前缀稳定性

`load_personal_memory_snapshot` / `personal_snapshot_lines`（`read/mod.rs`、`hub_search.rs`）按 `(table_revision, palace_revision)` 内存缓存，活跃卡按 `memory_kind ASC` → `created_at_ms ASC` → `card_id ASC` 追加稳定排序，确保新增卡片不平移既有 Prompt Cache 前缀行。`StartupSnapshotFreeze`（上限 256，LRU）与 `StartupSnapshotCache`（上限 32，LRU）支撑多会话高并发高命中率。

## 7. 治理、反思与淘汰

- **时间衰减**（`aging/decay.rs`）：`profile`/`preference` 基线半衰期约 365 天，`knowledge`/`procedure` 约 180 天，`experience` 约 60 天；动态 `strength_days = clamp(base × 1.8^min(success,8) × 0.65^min(fail,6), 14, 365)` 在 `decayed_score`、`should_auto_archive`、`fused_score`、`to_record` 与侧车构建时按 `stats-wal` 实时计算，不写回 `.md`；普通卡温和下限 0.50，`palace_anchor` 锚点卡下限 0.85 且永不自动归档。
- **活跃度 WAL**（`storage/stats_wal.rs`）：命中/引用/成功/失败事件只追加到 `.index/stats-wal.jsonl`，不反复改写卡文件；读路径经 `ArcSwap` 无锁读取，写路径持有跨进程 `stats-wal` 文件锁并同步真实 EOF；压实提交顺序固定为先原子切换 `CURRENT` 指向 `gen-<id> <consumed_wal>`，再裁剪已合并前缀并把 `CURRENT` 水位归零。
- **整理与清理**（`axon memory consolidate` / `POST /api/v1/memory/consolidate`）：清理超过 30 天的 `.trash/` 文件，对极低活性卡执行 `should_archive` 自动归档（可恢复），并自动合并同主题碎片卡，同时强制压实侧车并回补待生成向量；`--propose` 额外输出语义相似（cosine > 0.88）的合并建议簇，只给建议不改写卡片。`--dry-run` 仅输出计划（含本次可自动合并的簇数与卡片数）不落盘。Daemon 启动时同步注册已知工作区并回补待生成向量，之后每 6 小时自动执行一次非阻塞维护（独立线程 + 防重入原子锁），每轮运行 `run_background_maintenance_report`（清理、自然归档、自动合并）。
- **同主题自动合并**（`library_auto_merge.rs` + `hub_background.rs`）：仅处理 `experience` / `knowledge` / `procedure` 的非锚点活跃卡，排除 `archived`、被替代与个人类型；同 namespace、同 kind 共享小写标签分组，组内按 `(confidence_bp + importance_bp, updated_at_ms, u64::MAX - card_id)` 取质量最高者为规范卡，与其余卡的主题 token Jaccard `>= 0.55` 且簇成员 `>= 3` 时成簇。合并把碎片摘要（每个最多 600 字）与证据（最多 1,200 字）以 `[自动合并来源] <uri> (memoryId=<id>)` 标记追加到规范卡 `evidence`（总上限 19,500 字，超限碎片跳过且保持活跃），补 `derived_from`、合并 tags、继承空 `anti_pattern`，规范卡 `updated_at_ms` 刷新为本次时间，碎片置 `archived`。每库每轮最多 8 簇、每组截 96 卡、每簇最多 12 卡；`auto_merge_similar_cards(now, dry_run=true)` 只返回计划；幂等由标记与归档态保证。`consolidate` 输出 `autoMergedClusters` 与 `autoMergedCards`。
- **访问强化与反馈调权**：`Recalled` / `Injected` / `Cited` usage 事件刷新卡的 `last_active_ms`，衰减时钟随访问回拨；`success` / `cited` / `fail` 计数进入 `feedback_mult` 动态调权（范围 0.45 到 1.35）。
- **写入遥测**（`memory_metrics.rs::MemoryWriteSample`）：每次 `builtin.memory_write` 调用追加一条 `kind=write` 样本到 `data/memory-metrics/samples-*.jsonl`，字段为 `status`（`accepted` / `merged` / `revised` / `rejected_validation` / `similar_blocked` / `anti_pattern_blocked` / `admission_rejected` / `error`）、`memoryKind`、`summaryTokens`、`titleChars`、`triggerCueChars`、`antiPatternChars`、`tagCount`、`mergedExisting`、`supersededCount`、`similarityBp`、`namespace`、`elapsedMs`；只记形状与计数，不落正文。
- **资源采样**（`runtime/resource_metrics.rs`）：`data/resource-metrics/` 每 30 秒一条，`ResourceSample` 含 `activeTurns`、`lastTurnToolRounds`、`lastTurnTotalMs`、`lastTurnToolResultBytes` 四个回合活性字段（`turn_activity.rs`，每轮工具 1 次 Relaxed 原子累加，回合结束写回）。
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
| `crates/axon-memory/src/library_similar.rs` | 近似重复闸门与反模式约束的 token Jaccard 检索 |
| `crates/axon-memory/src/library_auto_merge.rs` | 同主题 ≥3 条卡片的确定性自动合并（规划、证据融合、归档与幂等） |
| `crates/axon-memory/src/storage/` | 原子写与跨进程锁、watcher、stats WAL、质量日志 |
| `crates/axon-memory/src/{hub,hub_search,hub_write_precheck,hub_background,read,library_query}.rs` | `MemoryHub` / 编排器、多作用域、写入预检、后台维护汇总、快照行与时间轴 |
| `crates/axon-memory/src/{aging,index,embedding}/` | 衰减、分词与倒排辅助、向量 provider 与存储 |
| `crates/axon-memory-mmap/src/layout.rs` | 侧车二进制布局契约与安全切片 |
| `crates/axon-memory-simd/src/` | AVX2 / NEON / 标量向量距离与 SQ8 TopK |
| `crates/axon-cli/src/memory_commands/` | `axon memory` 全部子命令与管理面适配 |
| `crates/axon-cli/src/run_commands/run_memory_recall_budget.rs` | 自动召回摘要压缩与预算装箱统计 |
| `crates/axon-cli/src/tools/orchestrator_memory_write_telemetry.rs` | 写入回执分类与写入遥测采集 |
| `crates/axon-agent-runtime/src/memory/` | 内置工具派发、写入/反思/治理适配 |
| `crates/axon-agent-runtime/src/turn_activity.rs` | 回合活性与工具轮次原子计数 |

## 12. 认知原则与实现对照

| 原则 | 认知理论 | Axon 实现 | 证据入口 |
| --- | --- | --- | --- |
| 秩序与成本 | 图书馆学：编目、分层、省 Token | L0 `palace/*.md` 常驻注入（单文件 ≤ 4 KiB、最多 16 份）→ L1 摘要（`summary` ≤ 160 token）→ L2 全文按需 `memory_read`；URI 命名空间 `mem://p/`、`mem://w/<ns>/`；BM25 + 向量 + 治理混合检索；1024 预算装箱与摘要压缩 | `library_card_ops.rs::read_palace_documents`、`knapsack.rs`、`run_memory_recall_budget.rs` |
| 主动与防呆 | 记忆宫殿：固定巡检路线、高显著性锚点 | `palace` 文档经 `personal_snapshot_lines` / `load_personal_memory_snapshot` 在启动快照注入（同内容同字节，保 Prompt Cache）；`palace_anchor` 卡永不自动归档、衰减下限 0.85、预算装箱先保底 | `library_query.rs`、`aging/mod.rs`、`aging/decay.rs` |
| 关联与推理 | 知识图谱 + 多模态统一 | 卡片 frontmatter 的 `depends_on` / `derived_from` / `caused_by` 编入 CSR 边表，检索 Top5 种子沿边扩 1~2 跳（最多补 8 个未入池行，二跳权重 0.75，Supersedes 不扩散）；查询可带图片引用做多模态 embedding | `sidecar_build.rs`、`pipeline.rs`、`embedding/mod.rs` |
| 时间与代谢 | 艾宾浩斯遗忘曲线：访问强化、动态衰减、冷热沉降 | 按 kind 基线（365 / 180 / 60 天）× success/fail 反馈计算动态半衰期（14 到 365 天）指数衰减，Recalled/Injected/Cited 事件刷新 `last_active_ms`，`feedback_mult` 按 success/cited/fail 调权；`should_auto_archive` 归档极低活性卡，6 小时后台维护自动沉降 | `aging/decay.rs`、`storage/stats_wal.rs`、`daemon_memory_maintenance.rs` |
| 演化与提纯 | 睡眠巩固 + 预测编码：只重记惊奇与纠偏 | 写入闸门：同 kind 活跃卡 token Jaccard ≥ 0.85 拒写、`anti_pattern` 覆盖度 ≥ 60% 拒写（纠偏走 `supersedes_memory_ids` / `revise_in_place`）；同主题 ≥3 条碎片卡自动合并并归档；6 小时后台维护清理回收站、自动归档、回补向量与侧车压实；`consolidate --propose` 输出语义相似簇建议 | `library_similar.rs`、`library_auto_merge.rs`、`memory_tool_write.rs`、`memory_consolidation.rs` |
| 效率与自愈 | 快慢系统 + 条件反射：热区直觉、按需深挖、动态调权 | 快：自动召回预算装箱（1024 token，摘要压缩到 160）；慢：`builtin.memory_search` / `memory_read` 按需全文；成败反馈注入 `feedback_mult`；删 `.index/` 或损坏时先用内存索引正常召回并在数秒内后台重建 | `run_memory_recall.rs`、`pipeline_types.rs`、`sidecar_snapshot_loader.rs` |

## 10. 超低噪召回与自演化关系图谱

- **超低噪召回**：中英文停用词过滤、`extract_query_focus` 自动召回焦点提纯（剥离代码块与堆栈帧）、字段信噪比加权（CJK 单字 `0.30x`、精确 `trigger_cue`）、校准 RRF、大库（`>= 16` 卡）IDF 覆盖度闸门（纯文本多词查询覆盖 `< 0.22` 且低分拦截）、`QueryIntent` 破平亲和度（`1.08x`）以及轻量软 MMR 多样性去重；无 `.index/` 内存回退检索（`retrieval/fallback_search.rs`）与侧车路径保持同一策略。
- **写入质量与单一密钥守卫**：明文密钥/私钥扫描器统一收敛于 `axon-memory/src/storage/secret_guard.rs`；新增极性逻辑矛盾检测（`library_contradiction.rs`，禁止 vs 必须）、空标签自动提取（最多 3 个高信息短词）、同摘要合并保留既有锚点与图谱边（只做并集与布尔 OR）、预测编码低惊奇度自动强化既有卡以及多模态（PNG/GIF/JPEG/WebP/WAV/PDF/文本）本地关键词编目。
- **关系持续自动联动**：`telemetry/coactivation.json` 持久化 Hebbian 共现对（独立于 `.index/`，不改 `.md`）；`supersedes` 级联重定向下游 `depends_on`/`caused_by`，`forget`/`delete` 自动清理悬空边，上游 `disputed` 动态传播 `upstream_disputed=true`（`0.82x`）；写后自动关联上下文与语义/词面邻居；后台巩固每小时执行替代链压缩、悬空清理、孤岛补边与高频共现晋升为永久 `.md` 边。
- **活体图谱质量指标**：`axon memory quality` 输出 `orphanActiveRecords`、`graphConnectivityBasisPoints`、`coactivationPairCount`、`unresolvedContradictionCount`。

## 五、 窗口级 L0 自动装载、缓存安全与多层级工具协同

- **Workspace L0 锚点快照**：会话启动或换窗时从当前工作区的 `palace/` 与强锚点卡片（非归档、未被替代、置信度 >= 0.4）生成确定性 `<workspace-memory-context>`，按 `(created_at_ms ASC, card_id ASC)` 追加稳定排序并随窗口冻结；属于 Workspace 级稳定前缀（不跨 Workspace 污染），换窗时与 `AGENTS.md` / `available-skills-context` 一并保留。
- **跨层与同窗口命中去重**：在 `<runtime-constraints>` 与 `<agent-context-snapshot>` 生成前过滤已出现在 `<personal-memory-context>` / `<workspace-memory-context>` 或历史 `<agent-context-snapshot>` 中的命中摘要（绝不因 `AGENTS.md` 或技能目录误伤普通记忆命中）。换窗后旧快照退出历史，非 L0 记忆自动恢复召回。
- **换窗骨架记忆定位符**：`collect_recent_tool_locators` 从 `builtin.memory_search` / `builtin.memory_read` / `builtin.memory_write` 工具结果中提取 `uri` / `uris`，新窗口可直接回读对应卡片而不失忆。
- **多层级工具契约**：
  - `builtin.memory_search`（schema v5）支持可选 `modality` 与 `memory_kinds`（类型枚举去重数组）过滤，命中 JSON 返回 `upstreamDisputed` 与 `graphEdgeCount`。
  - `builtin.memory_read`（schema v2）支持单次合计最多 10 张卡片，返回 1 跳 `relatedNeighbors`（`edgeType` / `targetUri` / `summary`，子代理自动隔离 `mem://p/`）、`upstreamDisputed`、`graphEdgeCount`，并异步记录 `Cited` 与同次共读的 Hebbian 共激活。
  - `builtin.memory_write`（schema v12）支持可选 `palace_loci`、`modality`（枚举校验）、`context_uris` 与 `SecretRejected` 凭据拦截。
