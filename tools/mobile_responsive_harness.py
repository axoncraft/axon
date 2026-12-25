#!/usr/bin/env python3
"""Axon Mobile CDP 响应式巡检基础设施：模拟桥接、视口矩阵与最小 RFC6455 客户端。"""

from __future__ import annotations

import base64
import http.server
import json
import os
import shutil
import socket
import struct
import time
import urllib.request
from typing import Any

VIEWPORTS: tuple[dict[str, Any], ...] = (
    {"name": "phone-narrow-360", "w": 360, "h": 780, "touch": True, "expectClass": "compact", "expectUltra": True, "expectShort": False},
    {"name": "phone-se-375", "w": 375, "h": 667, "touch": True, "expectClass": "compact", "expectUltra": True, "expectShort": False},
    {"name": "phone-main-393", "w": 393, "h": 852, "touch": True, "expectClass": "compact", "expectUltra": False, "expectShort": False},
    {"name": "phone-large-430", "w": 430, "h": 932, "touch": True, "expectClass": "compact", "expectUltra": False, "expectShort": False},
    {"name": "phone-landscape-844", "w": 844, "h": 390, "touch": True, "expectClass": "compact", "expectUltra": False, "expectShort": True},
    {"name": "fold-cover-340", "w": 340, "h": 840, "touch": True, "expectClass": "compact", "expectUltra": True, "expectShort": False},
    {"name": "fold-inner-712", "w": 712, "h": 840, "touch": True, "expectClass": "medium", "expectUltra": False, "expectShort": False},
    {"name": "tablet-slideover-320", "w": 320, "h": 1024, "touch": True, "expectClass": "compact", "expectUltra": True, "expectShort": False},
    {"name": "tablet-portrait-834", "w": 834, "h": 1194, "touch": True, "expectClass": "medium", "expectUltra": False, "expectShort": False},
    {"name": "tablet-land-1194", "w": 1194, "h": 834, "touch": False, "expectClass": "expanded", "expectUltra": False, "expectShort": False},
    {"name": "tablet-land-1366", "w": 1366, "h": 1024, "touch": False, "expectClass": "expanded", "expectUltra": False, "expectShort": False},
)

THEMES = ("paper", "obsidian")

HARNESS_BRIDGE_JS = r"""
(() => {
  if (window.__TAURI_INTERNALS__) return;
  if (typeof window.name === 'string' && window.name.startsWith('__AXON_THEME__:')) {
    try {
      localStorage.setItem('axon.theme', window.name.slice('__AXON_THEME__:'.length));
    } catch {}
  }
  const nowMs = Date.now();
  const sampleAnswerText =
    "已为手机、折叠屏与平板横屏完成五态自适应与右侧停靠面板验证。\n\n```powershell\nping -n 3 10.99.0.1\n```";
  const sampleProfile = {
    id: 'prof-1',
    name: 'Studio Daemon',
    endpoint: 'https://daemon.example.invalid:9443',
    mode: 'gateway',
    tls: 'pinned',
    lastSeenMs: nowMs,
  };
  const sampleSession = {
    id: 'sess-1',
    title: 'Axon Mobile UI 全端适配验收会话',
    channel: 'mobile',
    destination: '',
    audience: 'private',
    interaction_count: 2,
    created_at: nowMs - 120000,
    updated_at: nowMs - 60000,
    pinned: true,
    archived: false,
    pending: false,
    draft: false,
    running: false,
  };
  const sampleWorkspaces = [
    {
      id: 'ws-1',
      name: 'axon-code',
      path: 'axon-code',
      active: true,
      removable: false,
      sessions: [sampleSession],
    },
  ];
  const sampleConfig = {
    toml_content: '',
    env_vars: ['AXON_GATEWAY_KEY'],
    config_path: 'config.toml',
    providers: [
      {
        name: 'primary-gateway',
        protocol: 'openai_responses',
        base_url: 'https://api.example.invalid/v1',
        api_key_env: 'AXON_GATEWAY_KEY',
        api_key_configured: true,
        wire_transport: 'http',
        priority: 1,
        weight: 1,
        enabled: true,
      },
    ],
    models: [
      {
        name: 'axon-reasoner-pro',
        id: 'axon-reasoner-pro',
        provider: 'primary-gateway',
        context_window: 128000,
        max_output_tokens: 8192,
        supports_vision: true,
        supports_embedding: false,
        embedding_dimension: 0,
        requires_reasoning_content_on_assistant_messages: false,
        thinking_off_wire: 'default',
      },
      {
        name: 'axon-fast',
        id: 'axon-fast',
        provider: 'primary-gateway',
        context_window: 128000,
        max_output_tokens: 4096,
        supports_vision: false,
        supports_embedding: false,
        embedding_dimension: 0,
        requires_reasoning_content_on_assistant_messages: false,
        thinking_off_wire: 'default',
      },
    ],
    provider_protocols: ['openai_responses'],
    provider_wire_transports: ['http'],
    specs: [
      { key: 'general.language', kind: 'string', editable: true, description: '界面展示语言', setup_module: 'general', default_value: 'zh-CN', options: ['zh-CN', 'en'], depends_on: [] },
      { key: 'agent.default_model', kind: 'string', editable: true, description: '默认推理模型', setup_module: 'agent', default_value: 'axon-reasoner-pro', options: [], depends_on: [] },
      { key: 'agent.max_turns', kind: 'unsigned', editable: true, description: '单次最大推理轮次', setup_module: 'agent', default_value: '32', options: [], depends_on: [] },
      { key: 'memory.auto_capture', kind: 'bool', editable: true, description: '自动抽取会话长期记忆', setup_module: 'memory', default_value: 'true', options: [], depends_on: [] },
    ],
    flat_values: {
      'general.language': 'zh-CN',
      'agent.default_model': 'axon-reasoner-pro',
      'agent.reasoning_effort': 'medium',
      'agent.max_turns': 32,
      'memory.auto_capture': true,
    },
  };
  const sampleMemories = [
    {
      memoryId: '101', memoryKind: 'profile', scope: 'personal', state: 'active',
      title: '移动端操作习惯', uri: 'memory:101', tags: ['触控'], createdAtMs: nowMs - 600000,
      evidence: '用户确认了触控热区要求', triggerCue: '设计手机按钮时', body: '小屏保持单列布局。',
      memorySummary: '移动端保持原生紧凑排布与透明 44px 触控热区',
      confidenceBasisPoints: 9600,
      decayedScoreBasisPoints: 9300,
      halfLifeDays: 30,
      updatedAtMs: nowMs - 300000,
      lastActiveAtMs: nowMs - 300000,
      archivedAtMs: null,
    },
    {
      memoryId: '102', memoryKind: 'knowledge', scope: 'workspace', state: 'active',
      title: '手势导航', namespaceRef: 'workspace:axon-code', uri: 'memory:102', tags: ['手势'],
      evidence: '窄屏导航验收结果', body: '不接管左侧系统返回。', createdAtMs: nowMs - 950000,
      memorySummary: '全面屏手势模式下避让左侧系统返回热区',
      confidenceBasisPoints: 9100,
      decayedScoreBasisPoints: 8900,
      halfLifeDays: 30,
      updatedAtMs: nowMs - 900000,
      lastActiveAtMs: nowMs - 900000,
      archivedAtMs: null,
    },
  ];

  let cbSeq = 1;
  let listenerSeq = 1;
  const callbacks = new Map();
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
    unregisterListener: (_event, id) => {
      callbacks.delete(id);
    },
  };
  window.__TAURI_INTERNALS__ = {
    transformCallback: (fn, once) => {
      const id = cbSeq++;
      callbacks.set(id, (...args) => {
        if (once) callbacks.delete(id);
        return fn(...args);
      });
      return id;
    },
    unregisterCallback: (id) => { callbacks.delete(id); },
    convertFileSrc: (path) => path,
    metadata: { currentWindow: { label: 'main' }, currentWebview: { label: 'main' } },
    invoke: async (cmd, args) => {
      if (cmd === 'plugin:event|listen') {
        return listenerSeq++;
      }
      if (cmd === 'plugin:event|unlisten') {
        return null;
      }
      switch (cmd) {
        case 'clipboard_write_text':
          window.__axonLastClipboardText = String(args?.text ?? '');
          return null;
        case 'clipboard_read_text':
          return typeof window.__axonLastClipboardText === 'string' ? window.__axonLastClipboardText : '';
        case 'connection_state':
          return {
            needsOnboarding: false,
            activeId: 'prof-1',
            activeLabel: 'Studio Daemon',
            mode: 'gateway',
            latencyMs: 14,
            health: { dot: 'done', detail: '已连接本地测试预览主机' },
            profiles: [sampleProfile],
          };
        case 'desktop_preferences': {
          const cachedTheme = localStorage.getItem('axon.theme');
          return {
            theme: cachedTheme === 'obsidian' ? 'obsidian' : 'paper',
            notificationsEnabled: true,
            sidebarCollapsed: false,
          };
        }
        case 'desktop_set_theme':
        case 'desktop_set_notifications':
        case 'desktop_set_sidebar_collapsed':
          return { theme: localStorage.getItem('axon.theme') === 'obsidian' ? 'obsidian' : 'paper', notificationsEnabled: true, sidebarCollapsed: false };
        case 'workspace_list':
          return sampleWorkspaces;
        case 'config_read':
          return sampleConfig;
        case 'mobile_device_capabilities':
          return {
            hasHardwareKeyboard: document.documentElement.dataset.physicalKeyboard === 'true',
            navMode: 'gesture',
            insets: {
              safeTop: 0, safeRight: 0, safeBottom: 0, safeLeft: 0,
              imeBottom: 0, gestureLeft: 24, gestureRight: 24,
              navMode: 'gesture', rootWidth: window.innerWidth, rootHeight: window.innerHeight,
            },
          };
        case 'mobile_notification_prefs':
          return { permission: 'granted', pushEnabled: true, previewMode: 'summary' };
        case 'system_info':
          return { app_version: '0.0.7', github: { license: 'MIT' } };
        case 'cron_list':
          return { jobs: [], total: 0, page: 1, pageSize: 20, hasMore: false };
        case 'goal_list':
          return { goals: [], returned: 0, truncated: false };
        case 'conversation_history':
          return {
            interactions: [
              {
                interactionId: 'int-1',
                status: 'completed',
                channel: 'mobile',
                client: 'mobile',
                receivedAtMs: nowMs - 120000,
                content: '请帮我验证多端响应式与 Split Inspector 停靠布局。',
                attachments: [],
                model: 'axon-reasoner-pro',
                reasoningEffort: 'medium',
                answerText: sampleAnswerText,
                toolNames: [],
                metrics: {
                  activeMs: 1850,
                  ttftMs: 240,
                  generationSpeedTpsX10: 420,
                  toolCalls: 1,
                  inputTokens: 1200,
                  cacheReadTokens: 600,
                  cacheWriteTokens: 0,
                  outputTokens: 320,
                  reasoningTokens: 120,
                },
                elapsedMs: 1850,
              },
            ],
            jobs: [
              {
                jobId: 'job-1',
                kind: 'shell',
                startedAtMs: nowMs - 110000,
                status: 'completed',
                elapsedMs: 1200,
                exitCode: 0,
              },
            ],
            sessionUsage: {
              inputTokens: 1200,
              cacheReadTokens: 600,
              cacheWriteTokens: 0,
              outputTokens: 320,
              reasoningTokens: 120,
              totalTokens: 2240,
            },
            sessionElapsedMs: 1850,
            sessionPlan: null,
            session: {
              kind: 'primary',
              origin: 'human',
              writable: true,
              canInterrupt: false,
              canAnswerQuestions: true,
              provider: 'primary-gateway',
              model: 'axon-reasoner-pro',
              modelName: 'axon-reasoner-pro',
              interactionCount: 1,
              latestInteractionId: 'int-1',
            },
            effectiveModel: null,
            reflectionNotice: null,
          };
        case 'conversation_history_events':
          return {
            interactionId: 'int-1',
            events: [
              {
                eventType: 'wire_event',
                cursor: null,
                replay: true,
                payloadJson: JSON.stringify({
                  schemaVersion: 'axon.wire.v3',
                  eventId: 'ev-1',
                  correlationId: 'history',
                  interactionId: 'int-1',
                  session: { sessionId: 'sess-1' },
                  sequence: 1,
                  recordedAtMs: nowMs - 120000,
                  kind: {
                    type: 'userMessage',
                    payload: {
                      partId: 'part-user-1',
                      messageId: 'msg-user-1',
                      content: '请帮我验证多端响应式与 Split Inspector 停靠布局。',
                    },
                  },
                }),
              },
              {
                eventType: 'wire_event',
                cursor: null,
                replay: true,
                payloadJson: JSON.stringify({
                  schemaVersion: 'axon.wire.v3',
                  eventId: 'ev-2',
                  correlationId: 'history',
                  interactionId: 'int-1',
                  session: { sessionId: 'sess-1' },
                  sequence: 2,
                  recordedAtMs: nowMs - 118000,
                  kind: {
                    type: 'assistantMessage',
                    payload: {
                      partId: 'part-assistant-1',
                      messageId: 'msg-assistant-1',
                      content: sampleAnswerText,
                      delta: false,
                    },
                  },
                }),
              },
              {
                eventType: 'turn_completed',
                cursor: null,
                replay: true,
                payloadJson: JSON.stringify({
                  interactionId: 'int-1',
                  response: sampleAnswerText,
                  status: 'completed',
                }),
              },
            ],
            nextAfter: 3,
            hasMore: false,
            tailSequence: 3,
            tailCursor: null,
          };
        case 'conversation_session_subagents':
          return { sessionId: 'sess-1', subagents: [] };
        case 'conversation_session_questions':
          return [];
        case 'conversation_context_snapshot':
          return {
            sessionId: 'sess-1',
            snapshot: {
              currentContextTokens: 12400,
              contextWindow: 128000,
              composition: { systemPromptTokens: 2100, toolDefinitionTokens: 3200, conversationTokens: 7100 },
              updatedAtMs: nowMs - 5000,
              source: 'runtime',
            },
          };
        case 'conversation_session_live':
          return {
            sessionId: 'sess-1',
            running: false,
            leaseRemainingMs: null,
            lastFrameSequence: 0,
            idleForMs: 0,
            queuedTurns: 0,
          };
        case 'conversation_session_jobs':
          return {
            sessionId: 'sess-1',
            epoch: 'ep-1',
            jobIds: [],
            settled: [
              {
                jobId: 'job-1',
                kind: 'shell',
                startedAtMs: nowMs - 110000,
                status: 'completed',
                elapsedMs: 1200,
                exitCode: 0,
              },
            ],
          };
        case 'conversation_job_output':
          return {
            sessionId: 'sess-1',
            jobId: 'job-1',
            offset: 0,
            nextOffset: 0,
            text: 'OK\n',
            eof: true,
            running: false,
            status: 'completed',
            exitCode: 0,
            elapsedMs: 1200,
            fullOutputAvailable: true,
            unavailable: null,
          };
        case 'conversation_watch_turns':
        case 'conversation_watch_notifications':
        case 'conversation_set_active_session':
        case 'conversation_unsubscribe':
          return null;
        case 'memory_scopes':
          return { status: 'memory_ready', scopes: [
            { scope: 'personal', scopeKind: 'personal', namespaceRef: 'personal:owner', label: '个人记忆', recordCount: 1 },
            { scope: 'workspace:axon-code', scopeKind: 'workspace', namespaceRef: 'workspace:axon-code', label: 'axon-code', recordCount: 1 },
          ] };
        case 'memory_stats':
        case 'memory_list': {
          const visible = sampleMemories.filter(r => (!args.scope || args.scope === 'all' || [r.scope, r.namespaceRef].includes(args.scope))
            && (args.status === 'all' || Boolean(r.archivedAtMs) === (args.status === 'archived')));
          const records = visible.filter(r => (!args.memoryKind || args.memoryKind === 'all' || r.memoryKind === args.memoryKind)
            && (!args.query || JSON.stringify(r).includes(args.query))).map(r => ({...r, matchSource: args.query ? 'lexical' : undefined}));
          return { status: 'memory_ready', scope: args.scope || 'all', totalRecords: visible.length, supersededRecords: 0,
            activeRecords: visible.filter(r => !r.archivedAtMs).length, archivedRecords: visible.filter(r => r.archivedAtMs).length,
            memoryKindCounts: [...new Set(visible.map(r => r.memoryKind))].map(memoryKind => ({memoryKind, count: visible.filter(r => r.memoryKind === memoryKind).length})),
            records, nextCursor: null };
        }
        case 'memory_get': {
          const record = sampleMemories.find(r => r.memoryId === args.memoryId);
          if (!record) throw new Error('找不到记忆');
          return { status: 'memory_ready', record, body: record.body, lineage: { supersedes: [], supersededBy: null } };
        }
        case 'memory_write':
        case 'memory_update': {
          const prior = sampleMemories.find(r => r.memoryId === args.memoryId);
          const record = args.input.reviseInPlace && prior ? prior : {memoryId: String(Date.now()), scope: prior?.scope || 'personal'};
          Object.assign(record, args.input, {memorySummary: args.input.summary, state: 'active', updatedAtMs: Date.now()});
          if (prior !== record) sampleMemories.unshift(record);
          if (prior && record !== prior) prior.archivedAtMs = Date.now();
          return { status: 'memory_written', records: [{...record, embeddingStatus: 'queued'}] };
        }
        case 'memory_unarchive':
        case 'memory_archive':
          sampleMemories.find(r => r.memoryId === args.memoryId).archivedAtMs = cmd === 'memory_archive' ? Date.now() : null;
          return { status: 'ok', memoryId: args.memoryId };
        case 'memory_forget':
        case 'memory_remove': {
          const i = sampleMemories.findIndex(r => r.memoryId === args.memoryId);
          if (i >= 0) sampleMemories.splice(i, 1);
          return { status: 'ok', memoryId: args.memoryId };
        }
        case 'memory_consolidate':
          return {
            status: 'memory_consolidated',
            trashCleaned: 0,
            autoArchived: 0,
            sidecarsCompacted: 1,
            embeddingsQueued: 0,
            indexGeneration: 'gen-mock',
          };
        case 'voice_config_read':
          return { frontModel: null, channels: [], models: [], protocols: ['volcengine-ark-multimodal', 'dashscope'], roles: ['asr', 'tts'] };
        case 'pricing_rules':
          return [];
        case 'pricing_auto_sync':
          return { jobExists: false, enabled: false };
        case 'mcp_list':
          return [];
        case 'skills_list':
          return [];
        case 'document_catalog':
          return [];
        case 'document_read':
          return { content: '# Axon Document\n', path: 'SOUL.md', exists: true };
        case 'persona_summary':
          return {
            soul: { file: 'SOUL.md', ready: true, identity: { name: 'Axon', address: 'axon', role: 'assistant' } },
            owner: { present: true, owner: 'default' },
            state: null,
            transitions: [],
            style: { revision: 1, entries: [] },
            database: { ready: true, schema: 'v1', bytes: 0 },
          };
        case 'usage_overview':
          return {
            summary: {
              requestCount: 0, successCount: 0, failureCount: 0, successRateBasisPoints: 0,
              totalTokens: 0, totalInputTokens: 0, cacheReadInputTokens: 0, cacheWriteInputTokens: 0,
              outputTokens: 0, reasoningOutputTokens: 0, cacheHitRateBasisPoints: 0,
              currentRpm: 0, currentTpm: 0, totalCostMicros: 0, costFormatted: '$0.00',
            },
            sparklines: { requests: [], tokens: [], costs: [] },
            activityHeatmap: { metric: 'tokens', buckets: [] },
            healthTimeline: { buckets: [] },
          };
        case 'usage_distribution':
          return { totalTokens: 0, totalCostMicros: 0, items: [], timeSeries: [] };
        case 'usage_diagnostics':
          return {
            sampleCount: 0,
            percentiles: {
              p50TtftMs: null, p90TtftMs: null, p95TtftMs: null, p99TtftMs: null,
              p50LatencyMs: null, p90LatencyMs: null, p95LatencyMs: null, p99LatencyMs: null,
            },
            scatterPoints: [],
            modelEfficiency: [],
          };
        case 'usage_events':
          return { events: [], nextCursor: null, hasMore: false, totalCount: 0 };
        case 'check_update':
          return { update_available: false, current: '0.0.7', latest: '0.0.7' };
        default:
          return null;
      }
    },
  };
})();
"""


def find_browser() -> str | None:
    candidates: list[str] = [
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
    ]
    for env_key in ("PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"):
        base = os.environ.get(env_key)
        if not base:
            continue
        candidates.extend([
            os.path.join(base, "Microsoft", "Edge", "Application", "msedge.exe"),
            os.path.join(base, "Google", "Chrome", "Application", "chrome.exe"),
        ])
    for name in ("msedge", "chrome", "google-chrome", "chromium", "chromium-browser"):
        found = shutil.which(name)
        if found:
            candidates.append(found)
    for item in candidates:
        if os.path.isfile(item):
            return item
    return None


def pick_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


class QuietHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, format: str, *args: Any) -> None:
        return


class CdpClient:
    """最小 RFC6455 客户端，仅用 Python 标准库驱动 Chromium CDP。"""

    def __init__(self, ws_url: str) -> None:
        assert ws_url.startswith("ws://")
        rest = ws_url[len("ws://"):]
        host_port, path = rest.split("/", 1)
        host, port_s = host_port.split(":")
        self.sock = socket.create_connection((host, int(port_s)), timeout=15.0)
        key = base64.b64encode(os.urandom(16)).decode("ascii")
        req = (
            f"GET /{path} HTTP/1.1\r\n"
            f"Host: {host_port}\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\n"
            "Sec-WebSocket-Version: 13\r\n\r\n"
        )
        self.sock.sendall(req.encode("ascii"))
        buf = b""
        while b"\r\n\r\n" not in buf:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise RuntimeError("CDP websocket handshake failed")
            buf += chunk
        header, rest_buf = buf.split(b"\r\n\r\n", 1)
        if b" 101 " not in header.split(b"\r\n", 1)[0]:
            raise RuntimeError(f"CDP websocket upgrade rejected: {header!r}")
        self._rx_buf = rest_buf
        self._seq = 0
        self.events: list[dict[str, Any]] = []

    def close(self) -> None:
        try:
            self.sock.close()
        except OSError:
            pass

    def _recv_exact(self, n: int) -> bytes:
        while len(self._rx_buf) < n:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise RuntimeError("CDP socket closed")
            self._rx_buf += chunk
        out = self._rx_buf[:n]
        self._rx_buf = self._rx_buf[n:]
        return out

    def _read_frame(self) -> tuple[bool, int, bytes]:
        b1, b2 = self._recv_exact(2)
        fin = bool(b1 & 0x80)
        opcode = b1 & 0x0F
        length = b2 & 0x7F
        if length == 126:
            length = struct.unpack("!H", self._recv_exact(2))[0]
        elif length == 127:
            length = struct.unpack("!Q", self._recv_exact(8))[0]
        if b2 & 0x80:
            mask = self._recv_exact(4)
            raw = bytearray(self._recv_exact(length))
            for i in range(length):
                raw[i] ^= mask[i % 4]
            payload = bytes(raw)
        else:
            payload = self._recv_exact(length)
        return fin, opcode, payload

    def _read_message(self) -> str:
        fragments: list[bytes] = []
        while True:
            fin, opcode, payload = self._read_frame()
            if opcode == 0x8:
                raise RuntimeError("CDP websocket closed by peer")
            if opcode == 0x9:
                self._send_frame(0xA, payload)
                continue
            if opcode in (0x1, 0x2, 0x0):
                fragments.append(payload)
                if fin:
                    return b"".join(fragments).decode("utf-8", errors="replace")

    def _send_frame(self, opcode: int, data: bytes) -> None:
        mask = os.urandom(4)
        header = bytearray([0x80 | opcode])
        n = len(data)
        if n < 126:
            header.append(0x80 | n)
        elif n < 65536:
            header.append(0x80 | 126)
            header.extend(struct.pack("!H", n))
        else:
            header.append(0x80 | 127)
            header.extend(struct.pack("!Q", n))
        header.extend(mask)
        masked = bytearray(data)
        for i in range(n):
            masked[i] ^= mask[i % 4]
        self.sock.sendall(bytes(header) + bytes(masked))

    def call(self, method: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
        self._seq += 1
        req_id = self._seq
        msg = json.dumps({"id": req_id, "method": method, "params": params or {}})
        self._send_frame(0x1, msg.encode("utf-8"))
        while True:
            raw = self._read_message()
            data = json.loads(raw)
            if "id" in data and data["id"] == req_id:
                if "error" in data:
                    raise RuntimeError(f"CDP {method} failed: {data['error']}")
                return data.get("result", {})
            if "method" in data:
                self.events.append(data)


def wait_cdp_target(port: int, deadline: float) -> str:
    url = f"http://127.0.0.1:{port}/json/list"
    while time.monotonic() < deadline:
        try:
            with urllib.request.urlopen(url, timeout=1.0) as resp:
                targets = json.loads(resp.read().decode("utf-8"))
                for t in targets:
                    if t.get("type") == "page" and "webSocketDebuggerUrl" in t:
                        return str(t["webSocketDebuggerUrl"])
        except Exception:
            time.sleep(0.1)
    raise RuntimeError(f"ERR: CDP target did not become ready on port {port}")
