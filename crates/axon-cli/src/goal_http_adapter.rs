//! 目标看板只读 HTTP 适配器。
//!
//! 只读：把 Work Ledger 的 Goal、Execution 与 Result 事实投影成看板载荷，
//! 不写账本、不改数据库 schema、不新增索引。桌面端因此不必直连运行态数据库，
//! 一律经这一面读取。
//!
//! 可见范围由服务端决定，不接受客户端传入任意作用域：固定为全局作用域加
//! Workspace 注册表里的全部工作区。

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::Instant,
};

use axon_daemon::GatewayHttpResponse;
use axon_daemon::GatewayHttpRouteHandler;
use axon_daemon::infrastructure::gateway_bridge::normalize_workspace_root;
use axon_daemon::infrastructure::goal_trace::{GOAL_LIST_FIELD, GoalTrace};
use axon_domain::{
    ExecutionId, ExecutionRecord, GoalDetailQuery, GoalId, GoalListQuery, GoalQueryScope,
    GoalRecord, ScopeRef,
};
use axon_session::{
    AXON_RUNTIME_DATA_DIR, CONTROL_DATABASE_FILE_NAME, ExecutionStore, GoalPage, GoalQueryService,
    InteractionQueryStore, ResultStore, RuntimeStore, SqliteRuntimeStore, WorkspaceRecord,
    WorkspaceStore, control_write_generation,
};
use serde_json::json;

use crate::workbench_http_adapter::{WORKBENCH_PATH_PREFIX, runtime_store};

#[path = "goal_http_views.rs"]
mod goal_http_views;

use goal_http_views::{DETAIL_EXECUTION_LIMIT, GoalCardView, goal_card_view, goal_detail_view};

/// 目标路由在 `/api/v1` 下的子路径。
const GOALS_SUBPATH: &str = "goals";
/// 列表默认条数，同时是硬上限。
const LIST_LIMIT: u32 = 256;
/// 列表读取错误码。
const INVALID_QUERY: &str = "invalid_query";
/// 目标不存在错误码。
const GOAL_NOT_FOUND: &str = "goal_not_found";
/// 账本读取失败错误码。
const QUERY_FAILED: &str = "goal_query_failed";
/// `limit` 越界文案。
const LIMIT_MESSAGE: &str = "limit 必须在 1 到 256 之间";
/// 目标不存在文案。
const NOT_FOUND_MESSAGE: &str = "目标不存在或已被清理";
/// 工作区标识非法文案。
const WORKSPACE_MESSAGE: &str = "workspaceId 不是合法的 Workspace 标识";

/// 可见作用域集合，以及这些作用域对应的工作区记录。
type VisibleScopes = (Vec<ScopeRef>, Vec<WorkspaceRecord>);

/// 目标看板读取缓存：进程内写入由 `control_write_generation` 原子代数即时失效；
/// 外部进程写入由后台观察线程读 `PRAGMA data_version` 兜底（约 10ms 节流）。
/// 观察线程把文件系统和 SQLite 的耗时从请求临界区彻底移走，命中路径只剩代数比对与响应克隆。
struct GoalListCacheState {
    observer: Arc<Mutex<rusqlite::Connection>>,
    created: Option<std::time::SystemTime>,
    data_version: i64,
    generation: u64,
    responses: HashMap<Option<String>, GatewayHttpResponse>,
}

static GOAL_LIST_CACHE: LazyLock<Mutex<HashMap<PathBuf, GoalListCacheState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

const GOAL_EXTERNAL_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_millis(10);
/// 文件身份（创建时间）只做低频兜底：常规跨进程写入由 10ms 的 `PRAGMA data_version`
/// 捕获，无需每次外部校验都付一次 Windows `GetFileAttributesEx` 成本。
const GOAL_CREATED_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

fn goal_cache_path(axon_root: &Path) -> PathBuf {
    axon_root
        .join(AXON_RUNTIME_DATA_DIR)
        .join(CONTROL_DATABASE_FILE_NAME)
}

/// 请求路径上的状态就绪检查：只做代数比对，不做任何数据库或文件系统 I/O。
fn ensure_cache_state(
    states: &mut HashMap<PathBuf, GoalListCacheState>,
    db_path: &Path,
    generation: u64,
) -> Option<()> {
    if let Some(state) = states.get_mut(db_path) {
        if state.generation != generation {
            state.generation = generation;
            state.responses.clear();
        }
        return Some(());
    }
    let observer = rusqlite::Connection::open(db_path).ok()?;
    observer
        .busy_timeout(std::time::Duration::from_secs(5))
        .ok()?;
    let data_version = observer
        .query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
        .ok()?;
    let created = fs::metadata(db_path)
        .and_then(|metadata| metadata.created())
        .ok();
    LazyLock::force(&GOAL_CACHE_WATCHER);
    states.insert(
        db_path.to_path_buf(),
        GoalListCacheState {
            observer: Arc::new(Mutex::new(observer)),
            created,
            data_version,
            generation,
            responses: HashMap::new(),
        },
    );
    Some(())
}

/// 后台观察线程：按节流节拍刷新所有已登记库的 `data_version`，变化即刻清空响应缓存。
/// SQLite 观察连接与 `fs::metadata` 都在全局缓存锁之外执行，绝不阻塞命中请求。
static GOAL_CACHE_WATCHER: LazyLock<()> = LazyLock::new(|| {
    let _ = std::thread::Builder::new()
        .name("goal-cache-watcher".to_owned())
        .spawn(|| {
            let mut last_created_check = Instant::now()
                .checked_sub(GOAL_CREATED_CHECK_INTERVAL)
                .unwrap_or_else(Instant::now);
            loop {
                std::thread::sleep(GOAL_EXTERNAL_CHECK_INTERVAL / 2);
                let paths: Vec<PathBuf> = GOAL_LIST_CACHE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .keys()
                    .cloned()
                    .collect();
                if paths.is_empty() {
                    continue;
                }
                let check_created = last_created_check.elapsed() >= GOAL_CREATED_CHECK_INTERVAL;
                if check_created {
                    last_created_check = Instant::now();
                }
                for path in paths {
                    let observer = GOAL_LIST_CACHE
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&path)
                        .map(|state| Arc::clone(&state.observer));
                    let Some(observer) = observer else {
                        continue;
                    };
                    let version = observer
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
                        .ok();
                    let created = check_created
                        .then(|| fs::metadata(&path).and_then(|m| m.created()).ok())
                        .flatten();
                    let mut states = GOAL_LIST_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(state) = states.get_mut(&path) {
                        let version = version.unwrap_or(state.data_version);
                        let created = created.or(state.created);
                        if state.created != created || state.data_version != version {
                            state.created = created;
                            state.data_version = version;
                            state.responses.clear();
                        }
                    }
                }
            }
        });
});

/// 目标看板 HTTP 适配器。
pub(crate) struct GoalHttpAdapter {
    axon_root: PathBuf,
}

impl GoalHttpAdapter {
    /// 以 Axon 运行时根目录构造。
    pub(crate) fn new(axon_root: PathBuf) -> Self {
        Self { axon_root }
    }

    /// 可见作用域：全局加全部已注册工作区，或客户端指定的单个工作区。
    ///
    /// 可见集合由服务端固定：客户端给 `workspaceId` 只是在这个固定集合里挑一个，
    /// 因此它必须命中 Workspace 注册表。未命中时返回 `None`，调用方给出空结果，
    /// 这样「已从注册表移除的工作区」里的目标不会因为客户端报出一个标识就被读到。
    fn visible_scopes(
        &self,
        workspace_id: Option<&str>,
    ) -> Result<Option<VisibleScopes>, GatewayHttpResponse> {
        let workspaces: Vec<WorkspaceRecord> = runtime_store(&self.axon_root)
            .list_workspaces()
            .map_err(|error| query_failed(&format!("读取工作区注册表失败：{error}")))?;
        if let Some(requested) = workspace_id {
            let scope = ScopeRef::workspace(requested.to_owned()).map_err(|_| {
                GatewayHttpResponse::error(400, INVALID_QUERY, WORKSPACE_MESSAGE, None)
            })?;
            let Some(matched) = workspaces
                .into_iter()
                .find(|record| record.workspace_id == requested)
            else {
                return Ok(None);
            };
            return Ok(Some((vec![scope], vec![matched])));
        }
        let mut scopes = Vec::with_capacity(workspaces.len().saturating_add(1));
        scopes.push(ScopeRef::global());
        scopes.extend(
            workspaces
                .iter()
                .map(|record| ScopeRef::workspace(record.workspace_id.clone()))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| query_failed("工作区注册表里存在非法的 Workspace 标识"))?,
        );
        Ok(Some((scopes, workspaces)))
    }

    /// 列表载荷。
    fn list(&self, query: Option<&str>) -> GatewayHttpResponse {
        let trace = GoalTrace::start(GOAL_LIST_FIELD);
        let response = self.cached_list(query);
        if let Some(trace) = trace {
            trace.finish(response.status.to_string().as_str());
        }
        response
    }

    fn cached_list(&self, query: Option<&str>) -> GatewayHttpResponse {
        let db_path = goal_cache_path(&self.axon_root);
        let key = query.map(ToOwned::to_owned);
        let generation = control_write_generation();
        {
            let mut states = GOAL_LIST_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if ensure_cache_state(&mut states, &db_path, generation).is_none() {
                return self.list_inner(query);
            }
            if let Some(hit) = states
                .get(&db_path)
                .and_then(|state| state.responses.get(&key))
            {
                return hit.clone();
            }
        }
        let response = self.list_inner(query);
        if response.status == 200 {
            let mut states = GOAL_LIST_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let generation = control_write_generation();
            if ensure_cache_state(&mut states, &db_path, generation).is_some() {
                if let Some(state) = states.get_mut(&db_path) {
                    if state.responses.len() >= 32 {
                        state.responses.clear();
                    }
                    state.responses.insert(key, response.clone());
                }
            }
        }
        response
    }

    fn list_inner(&self, query: Option<&str>) -> GatewayHttpResponse {
        let limit = match parse_limit(query) {
            Ok(limit) => limit,
            Err(message) => return GatewayHttpResponse::error(400, INVALID_QUERY, &message, None),
        };
        let workspace_filter = query_value(query, "workspaceId")
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        let (scopes, workspaces) = match self.visible_scopes(workspace_filter.as_deref()) {
            Ok(Some(visible)) => visible,
            // 指定的工作区不在注册表里：可见集合为空，不查库也不回 4xx。
            Ok(None) => {
                return GatewayHttpResponse::json(
                    200,
                    &json!({ "goals": Vec::<GoalCardView>::new(), "returned": 0, "truncated": false }),
                );
            }
            Err(response) => return response,
        };
        let store = runtime_store(&self.axon_root);
        // 一次取满硬上限：仓储内部按 `limit + 1` 探测是否还有下一页，因此单页读取
        // 与「翻页到 next_cursor 为空或达到 256 条」的收敛结果逐条相同，且只有一次查询。
        let page = match GoalQueryService::new(store.clone()).list(
            &scopes,
            &GoalListQuery {
                scope: GoalQueryScope::AllVisible,
                statuses: Vec::new(),
                limit: LIST_LIMIT,
                cursor: None,
            },
        ) {
            Ok(page) => page,
            Err(error) => return query_failed(&error.to_string()),
        };
        let cards = match self.collect_cards(&page, &workspaces) {
            Ok(cards) => cards,
            Err(error) => return query_failed(&error),
        };
        let available = cards.len();
        // `truncated` 表示「这次读取达到上限且仍有更多」：仓储给出下一页，
        // 或可见目标多于调用方要的条数，两者任一成立都为真。
        let truncated = page.next_cursor.is_some() || available > limit as usize;
        let goals: Vec<GoalCardView> = cards.into_iter().take(limit as usize).collect();
        GatewayHttpResponse::json(
            200,
            &json!({
                "goals": goals,
                "returned": goals.len(),
                "truncated": truncated,
            }),
        )
    }

    /// 为一页目标补最近执行、最近结果与工作区，并按最近活动降序排序。
    fn collect_cards(
        &self,
        page: &GoalPage,
        workspaces: &[WorkspaceRecord],
    ) -> Result<Vec<GoalCardView>, String> {
        let store = runtime_store(&self.axon_root);
        // 整页只做两次批量查询（最近执行 + 对应结果），加一次逐字稿会话判定，
        // 查询数与目标条数解耦，消除按目标逐条查库。
        let goal_ids: Vec<GoalId> = page.goals.iter().map(|goal| goal.goal_id.clone()).collect();
        let latest_executions = store
            .latest_executions_for_goals(&goal_ids)
            .map_err(|error| format!("读取目标执行失败：{error}"))?;
        let execution_ids: Vec<ExecutionId> = latest_executions
            .values()
            .map(|execution| execution.execution_id.clone())
            .collect();
        let latest_results = store
            .latest_results_for_executions(&execution_ids)
            .map_err(|error| format!("读取执行结果失败：{error}"))?;
        let mut facts = Vec::with_capacity(page.goals.len());
        for goal in &page.goals {
            let latest_execution = latest_executions.get(&goal.goal_id).cloned();
            let latest_result = latest_execution
                .as_ref()
                .and_then(|execution| latest_results.get(&execution.execution_id).cloned());
            facts.push((goal, latest_execution, latest_result));
        }
        let roots: Vec<axon_domain::DaemonSessionId> = facts
            .iter()
            .filter_map(|(_, execution, _)| {
                execution
                    .as_ref()
                    .and_then(|record| record.session_id.clone())
            })
            .collect();
        // 逐字稿就落在执行绑定的会话里：入口标识不需要任何映射。
        let sessions_with_turns = transcript_sessions(&store, &roots)?;
        let mut cards = Vec::with_capacity(facts.len());
        for (goal, latest_execution, latest_result) in facts {
            // 列表只按作用域标识取工作区：合同第 7.3 条把查询数上界固定为
            // 1 + 2N + 2（多出的 1 条是整页共用的逐字稿判定），逐个全局目标解析会话 cwd 会多出 N 条查询，因此这一步
            // 留给详情。列表里全局目标的工作区三段字段因此为空，界面据此降级为
            // 「查看详情」，由详情给出解析结果与进入会话的入口。
            let workspace = scope_workspace(goal, workspaces);
            cards.push(goal_card_view(
                goal,
                latest_execution.as_ref(),
                latest_result.as_ref(),
                workspace,
                &sessions_with_turns,
            ));
        }
        cards.sort_by(|left, right| {
            right
                .last_activity_at_ms
                .cmp(&left.last_activity_at_ms)
                .then_with(|| right.goal_id.cmp(&left.goal_id))
        });
        Ok(cards)
    }

    /// 详情载荷。
    fn detail(&self, goal_id: &str) -> GatewayHttpResponse {
        let goal_id = match GoalId::new(goal_id.to_owned()) {
            Ok(goal_id) => goal_id,
            Err(_) => {
                return GatewayHttpResponse::error(404, GOAL_NOT_FOUND, NOT_FOUND_MESSAGE, None);
            }
        };
        let (scopes, workspaces) = match self.visible_scopes(None) {
            Ok(Some(visible)) => visible,
            Ok(None) => {
                return GatewayHttpResponse::error(404, GOAL_NOT_FOUND, NOT_FOUND_MESSAGE, None);
            }
            Err(response) => return response,
        };
        let store = runtime_store(&self.axon_root);
        let view = match GoalQueryService::new(store.clone()).get(
            &scopes,
            &GoalDetailQuery {
                goal_id: goal_id.clone(),
                include_executions: true,
                include_events: false,
                limit: DETAIL_EXECUTION_LIMIT,
            },
        ) {
            Ok(Some(view)) => view,
            Ok(None) => {
                return GatewayHttpResponse::error(404, GOAL_NOT_FOUND, NOT_FOUND_MESSAGE, None);
            }
            Err(error) => return query_failed(&error.to_string()),
        };
        let workspace = resolve_workspace(
            &store,
            &view.goal,
            view.latest_execution.as_ref(),
            &workspaces,
        );
        // 详情同样一次批量取子会话映射：条数上限 8，查询数与会话条数无关。
        let roots: Vec<axon_domain::DaemonSessionId> = view
            .recent_executions
            .iter()
            .filter_map(|record| record.session_id.clone())
            .collect();
        let sessions_with_turns = match transcript_sessions(&store, &roots) {
            Ok(found) => found,
            Err(error) => return query_failed(&error),
        };
        let card = goal_card_view(
            &view.goal,
            view.latest_execution.as_ref(),
            view.latest_result.as_ref(),
            workspace,
            &sessions_with_turns,
        );
        let detail = goal_detail_view(
            card,
            &view.goal,
            &view.recent_executions,
            view.latest_result.as_ref(),
            &sessions_with_turns,
        );
        GatewayHttpResponse::json(200, &detail)
    }
}

impl GatewayHttpRouteHandler for GoalHttpAdapter {
    fn handle_request(
        &self,
        method: &str,
        path: &str,
        query: Option<&str>,
        _body: &[u8],
    ) -> Option<GatewayHttpResponse> {
        if method != "GET" {
            return None;
        }
        let subpath = path
            .strip_prefix(WORKBENCH_PATH_PREFIX)?
            .strip_prefix('/')?;
        let rest = subpath.strip_prefix(GOALS_SUBPATH)?;
        if rest.is_empty() {
            return Some(self.list(query));
        }
        // 只接受一层目标标识：更深的路径不属于本路由族，交回组合器。
        let goal_id = rest.strip_prefix('/')?;
        if goal_id.is_empty() || goal_id.contains('/') {
            return None;
        }
        Some(self.detail(goal_id))
    }
}

/// 判断这批执行实际会打开哪些会话，并一次查清哪些会话真有逐字稿。
///
/// 入口显示的是「这一轮实际所在会话」：历史执行若把逐字稿落在子会话，就查子会话；
/// 统一到主 turn 之后执行落在目标会话本身。查询固定一次，与执行条数无关。
fn transcript_sessions(
    store: &SqliteRuntimeStore,
    roots: &[axon_domain::DaemonSessionId],
) -> Result<std::collections::HashSet<String>, String> {
    let mut effective: Vec<axon_domain::DaemonSessionId> = Vec::with_capacity(roots.len());
    let mut seen = std::collections::HashSet::new();
    for root in roots {
        if seen.insert(root.as_str().to_owned()) {
            effective.push(root.clone());
        }
    }
    store
        .sessions_with_transcripts(&effective)
        .map_err(|error| format!("读取逐字稿会话失败：{error}"))
}
/// 解析 `limit`；缺省取硬上限，越界或非数字一律拒绝，不做静默夹取。
fn parse_limit(query: Option<&str>) -> Result<u32, String> {
    match query_value(query, "limit") {
        None => Ok(LIST_LIMIT),
        Some(raw) => match raw.trim().parse::<u32>() {
            Ok(value) if (1..=LIST_LIMIT).contains(&value) => Ok(value),
            _ => Err(LIMIT_MESSAGE.to_owned()),
        },
    }
}

/// 读取单个查询参数；空值与缺省同义。
fn query_value(query: Option<&str>, key: &str) -> Option<String> {
    query?.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        if name != key {
            return None;
        }
        Some(percent_decode(value))
    })
}

/// 最小百分号解码：`%XX` 还原为字节，非法序列原样保留。
///
/// 只服务查询串里的工作区标识：网关不提供解码器，而客户端可能带上编码过的标识。
fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
        {
            decoded.push(high * 16 + low);
            index += 3;
            continue;
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// 单个十六进制字符的取值。
const fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// 目标所属的工作区：按作用域标识命中注册表。
///
/// 这是**列表**用的口径，只做一次表内查找，不触发额外查询。
fn scope_workspace<'a>(
    goal: &GoalRecord,
    workspaces: &'a [WorkspaceRecord],
) -> Option<&'a WorkspaceRecord> {
    let workspace_id = goal.scope.workspace_id()?;
    workspaces
        .iter()
        .find(|record| record.workspace_id == workspace_id.as_str())
}

/// 解析目标所属的工作区（**详情**口径）。
///
/// Workspace 作用域的目标直接按标识命中注册表；**全局目标**按最近执行的会话 cwd
/// 精确匹配注册表根目录，匹配必须唯一。零个或多个匹配都返回 `None`，
/// 卡片上的工作区三段字段因此如实留空。
fn resolve_workspace<'a>(
    store: &SqliteRuntimeStore,
    goal: &GoalRecord,
    latest_execution: Option<&ExecutionRecord>,
    workspaces: &'a [WorkspaceRecord],
) -> Option<&'a WorkspaceRecord> {
    if let Some(workspace) = scope_workspace(goal, workspaces) {
        return Some(workspace);
    }
    let session_id = latest_execution?.session_id.as_ref()?;
    // 会话可能已被清理：取不到 cwd 就是「无法解析」，这是合法情形而不是错误。
    let session = store.get_session(session_id).ok()?;
    let cwd = normalize_workspace_root(&session.cwd);
    let mut matched = workspaces
        .iter()
        .filter(|record| normalize_workspace_root(&record.workspace_root) == cwd);
    let first = matched.next()?;
    matched.next().is_none().then_some(first)
}

/// 账本读取失败响应。
fn query_failed(message: &str) -> GatewayHttpResponse {
    GatewayHttpResponse::error(500, QUERY_FAILED, message, None)
}

#[cfg(test)]
#[path = "goal_http_adapter_tests.rs"]
mod goal_http_adapter_tests;

#[cfg(test)]
#[path = "goal_http_perf_tests.rs"]
mod goal_http_perf_tests;
