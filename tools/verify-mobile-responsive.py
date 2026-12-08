#!/usr/bin/env python3
"""Axon Mobile 11 视口 x 双主题无头 Chromium CDP 响应式自动巡检脚本。

使用 Python 标准库托管 crates/axon-mobile/ui/dist 并通过 CDP 逐视口核验：
1. 五态 dataset 属性（layoutClass / ultraCompact / shortViewport / orientation）；
2. 零横向溢出（scrollWidth <= innerWidth）；
3. 原生 Inset / IME 软键盘注入不出现双重空白或顶出视口；
4. 关键交互按钮命中尺寸在触控态均 >= 44px；
5. 零未捕获异常与 console.error，并输出巡检截图到 target/mobile-responsive-shots/。
"""

from __future__ import annotations

import base64
import functools
import http.server
import json
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

from mobile_responsive_harness import (
    HARNESS_BRIDGE_JS,
    THEMES,
    VIEWPORTS,
    CdpClient,
    QuietHandler,
    find_browser,
    pick_free_port,
    wait_cdp_target,
)

for _stream in (sys.stdout, sys.stderr):
    if hasattr(_stream, "reconfigure"):
        _stream.reconfigure(encoding="utf-8", errors="replace")

REPO_ROOT = Path(__file__).resolve().parent.parent
DIST_DIR = REPO_ROOT / "crates" / "axon-mobile" / "ui" / "dist"
SHOT_DIR = REPO_ROOT / "target" / "mobile-responsive-shots"


def run_audit() -> int:
    if not DIST_DIR.is_dir() or not (DIST_DIR / "index.html").is_file():
        print(f"ERR: missing mobile dist at {DIST_DIR}", file=sys.stderr)
        return 1

    browser = find_browser()
    if browser is None:
        print("ERR: no Chrome or Edge browser binary found", file=sys.stderr)
        return 1

    if SHOT_DIR.exists():
        shutil.rmtree(SHOT_DIR, ignore_errors=True)
    SHOT_DIR.mkdir(parents=True, exist_ok=True)

    handler = functools.partial(QuietHandler, directory=str(DIST_DIR))
    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    http_port = int(httpd.server_address[1])
    thread = threading.Thread(target=httpd.serve_forever, daemon=True)
    thread.start()

    cdp_port = pick_free_port()
    user_data_dir = tempfile.mkdtemp(prefix="axon-mobile-cdp-")
    proc = subprocess.Popen(
        [
            browser,
            "--headless=new",
            "--disable-gpu",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            "--touch-events=enabled",
            f"--remote-debugging-port={cdp_port}",
            f"--user-data-dir={user_data_dir}",
            "about:blank",
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )

    cdp: CdpClient | None = None
    failures: list[str] = []
    try:
        ws_url = wait_cdp_target(cdp_port, time.monotonic() + 15.0)
        cdp = CdpClient(ws_url)
        cdp.call("Page.enable")
        cdp.call("Runtime.enable")
        cdp.call("DOM.enable")
        cdp.call("Emulation.setFocusEmulationEnabled", {"enabled": True})
        cdp.call("Page.addScriptToEvaluateOnNewDocument", {"source": HARNESS_BRIDGE_JS})

        app_url = f"http://127.0.0.1:{http_port}/"
        checked_count = 0

        for theme in THEMES:
            for vp in VIEWPORTS:
                cdp.events.clear()
                cdp.call(
                    "Emulation.setDeviceMetricsOverride",
                    {
                        "width": vp["w"],
                        "height": vp["h"],
                        "deviceScaleFactor": 2,
                        "mobile": bool(vp["touch"]),
                    },
                )
                cdp.call(
                    "Emulation.setTouchEmulationEnabled",
                    {"enabled": bool(vp["touch"]), "maxTouchPoints": 5 if vp["touch"] else 1},
                )

                cdp.call(
                    "Runtime.evaluate",
                    {
                        "expression": (
                            f"window.name = '__AXON_THEME__:' + {json.dumps(theme)}; "
                            "window.__axonPrevDoc = true;"
                        ),
                    },
                )
                cdp.call("Page.navigate", {"url": app_url})

                # Wait for fresh document #root child mount (guarantees prev document unloaded)
                mount_deadline = time.monotonic() + 10.0
                mounted = False
                while time.monotonic() < mount_deadline:
                    probe = cdp.call(
                        "Runtime.evaluate",
                        {
                            "expression": (
                                "window.__axonPrevDoc !== true && "
                                "document.querySelector('#root')?.children.length > 0 && "
                                "document.querySelector('header') !== null"
                            ),
                            "returnByValue": True,
                        },
                    )
                    if probe.get("result", {}).get("value") is True:
                        mounted = True
                        break
                    time.sleep(0.1)

                if not mounted:
                    failures.append(f"{vp['name']}[{theme}]: page failed to mount header")
                    continue

                # Force touch dataset if mobile viewport in headless Windows where OS mouse is fine
                audit_js = r"""
                (() => {
                  const ds = document.documentElement.dataset;
                  const scrollW = document.documentElement.scrollWidth;
                  const innerW = window.innerWidth;
                  const innerH = window.innerHeight;
                  const header = document.querySelector('header');
                  const headerRect = header ? header.getBoundingClientRect() : null;
                  const rootEl = document.querySelector('#root');
                  const rootRect = rootEl ? rootEl.getBoundingClientRect() : null;

                  const visibleAside = Array.from(document.querySelectorAll('aside')).find((el) => {
                    const r = el.getBoundingClientRect();
                    return r.width > 0 && r.right > 0 && r.left >= 0 && r.left < innerW;
                  });
                  const visibleAsideWidth = visibleAside ? Math.round(visibleAside.getBoundingClientRect().width) : 0;
                  const textarea = document.querySelector('textarea[placeholder]');
                  const dockRect = textarea ? textarea.getBoundingClientRect() : null;
                  const dockFits =
                    headerRect !== null &&
                    dockRect !== null &&
                    headerRect.top >= -1 &&
                    headerRect.bottom <= dockRect.top + 1 &&
                    dockRect.bottom <= innerH + 1;

                  // Force coarse pointer state during touch-emulated hit check if host desktop mouse overrides OS media query
                  const prevPointer = ds.pointer;
                  if (%TOUCH_FLAG%) {
                    ds.pointer = 'coarse';
                  }

                  // Check coarse touch hit target dimensions (bounding rect OR expanded ::after hit box)
                  const badTargets = [];
                  if (ds.pointer === 'coarse') {
                    const buttons = document.querySelectorAll(
                      'header button, .axon-icon-btn, .axon-touch-target, .axon-page-btn, .axon-switch, .axon-btn, .axon-segment-btn'
                    );
                    for (const btn of buttons) {
                      const r = btn.getBoundingClientRect();
                      if (r.width === 0 || r.height === 0) continue;
                      const afterStyle = getComputedStyle(btn, '::after');
                      const hasAfter = afterStyle.content !== 'none' && afterStyle.content !== '';
                      const afterW = hasAfter ? (parseFloat(afterStyle.width) || 0) : 0;
                      const afterH = hasAfter ? (parseFloat(afterStyle.height) || 0) : 0;
                      const hitW = Math.max(r.width, afterW);
                      const hitH = Math.max(r.height, afterH);
                      const widthExempt = btn.classList.contains('axon-btn') || btn.classList.contains('axon-segment-btn') || btn.classList.contains('axon-hit-y');
                      if (hitH < 43.5 || (!widthExempt && hitW < 43.5)) {
                        badTargets.push((btn.getAttribute('aria-label') || btn.textContent || 'btn').trim() + ':' + Math.round(hitW) + 'x' + Math.round(hitH));
                      }
                    }
                  }
                  if (prevPointer !== undefined) {
                    ds.pointer = prevPointer;
                  } else {
                    delete ds.pointer;
                  }

                  // Test simulated native IME & safe area
                  let imeOk = false;
                  if (typeof window.__axonUpdateNativeInsets === 'function') {
                    window.__axonUpdateNativeInsets({
                      safeTop: 28, safeRight: 0, safeBottom: 24, safeLeft: 0,
                      imeBottom: 260, gestureLeft: 24, gestureRight: 24,
                      navMode: 'gesture', rootWidth: innerW, rootHeight: innerH
                    });
                    const cs = getComputedStyle(document.documentElement);
                    const effBottom = cs.getPropertyValue('--effective-safe-bottom').trim();
                    const kbOpen = document.documentElement.dataset.keyboardOpen;
                    const imeOverflow = document.documentElement.scrollWidth > window.innerWidth;
                    imeOk = effBottom === '0px' && kbOpen === 'true' && !imeOverflow;
                    window.__axonUpdateNativeInsets({
                      safeTop: 0, safeRight: 0, safeBottom: 0, safeLeft: 0,
                      imeBottom: 0, gestureLeft: 24, gestureRight: 24,
                      navMode: 'gesture', rootWidth: innerW, rootHeight: innerH
                    });
                  }

                  return {
                    layoutClass: ds.layoutClass,
                    ultraCompact: ds.ultraCompact === 'true',
                    shortViewport: ds.shortViewport === 'true',
                    pointer: ds.pointer,
                    visibleAsideWidth,
                    dockFits,
                    scrollW,
                    innerW,
                    innerH,
                    headerTop: headerRect ? Math.round(headerRect.top) : -1,
                    headerBottom: headerRect ? Math.round(headerRect.bottom) : -1,
                    rootHeight: rootRect ? Math.round(rootRect.height) : -1,
                    badTargets,
                    imeOk,
                    theme: ds.theme || document.documentElement.getAttribute('data-theme') || 'paper',
                  };
                })()
                """.replace("%TOUCH_FLAG%", "true" if vp["touch"] else "false")
                res = cdp.call("Runtime.evaluate", {"expression": audit_js, "returnByValue": True})
                if "exceptionDetails" in res:
                    failures.append(f"{vp['name']}[{theme}]: audit exception: {res['exceptionDetails']}")
                    continue
                val = res.get("result", {}).get("value")
                if not isinstance(val, dict):
                    failures.append(f"{vp['name']}[{theme}]: evaluate returned invalid result {res}")
                    continue

                if val["scrollW"] > val["innerW"]:
                    failures.append(f"{vp['name']}[{theme}]: horizontal overflow scrollW={val['scrollW']} > innerW={val['innerW']}")
                if val["layoutClass"] != vp["expectClass"]:
                    failures.append(f"{vp['name']}[{theme}]: layoutClass={val['layoutClass']} != {vp['expectClass']}")
                if val["ultraCompact"] != vp["expectUltra"]:
                    failures.append(f"{vp['name']}[{theme}]: ultraCompact={val['ultraCompact']} != {vp['expectUltra']}")
                if val["shortViewport"] != vp["expectShort"]:
                    failures.append(f"{vp['name']}[{theme}]: shortViewport={val['shortViewport']} != {vp['expectShort']}")
                if not val["dockFits"]:
                    failures.append(f"{vp['name']}[{theme}]: header or input dock occluded/out of viewport")
                if vp["expectClass"] == "expanded" and val["visibleAsideWidth"] < 275:
                    failures.append(f"{vp['name']}[{theme}]: expected 280px aside in expanded mode, got {val['visibleAsideWidth']}")
                if vp["expectClass"] == "medium" and (val["visibleAsideWidth"] < 50 or val["visibleAsideWidth"] > 64):
                    failures.append(f"{vp['name']}[{theme}]: expected 56px rail in medium mode, got {val['visibleAsideWidth']}")
                if vp["expectClass"] == "compact" and val["visibleAsideWidth"] != 0:
                    failures.append(f"{vp['name']}[{theme}]: unexpected visible aside width {val['visibleAsideWidth']} in compact mode")
                if val["badTargets"]:
                    failures.append(f"{vp['name']}[{theme}]: touch targets < 44px: {val['badTargets']}")
                if not val["imeOk"]:
                    failures.append(f"{vp['name']}[{theme}]: native IME inset check failed")

                # Capture clean home screen BEFORE opening settings/search overlays
                home_shot = cdp.call("Page.captureScreenshot", {"format": "png"})
                (SHOT_DIR / f"{vp['name']}-{theme}.png").write_bytes(base64.b64decode(home_shot["data"]))

                # Exercise multi-route flows on representative viewports
                if theme == "paper" and vp["name"] in {
                    "tablet-slideover-320",
                    "phone-narrow-360",
                    "phone-main-393",
                    "phone-landscape-844",
                    "fold-inner-712",
                    "tablet-land-1194",
                }:
                    interact_js = r"""
                    (async () => {
                      const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
                      const sendShortcut = (key) => window.dispatchEvent(new KeyboardEvent('keydown', { key, ctrlKey: true, bubbles: true }));
                      const routeOverflows = [];

                      // 1) Model picker check
                      const pickerBtn = document.querySelector('button[aria-label^="模型与推理等级："]');
                      let pickerOk = false;
                      if (pickerBtn) {
                        pickerBtn.click();
                        await sleep(60);
                        const expectCompactPicker = document.documentElement.dataset.layoutClass === 'compact' || document.documentElement.dataset.shortViewport === 'true';
                        if (expectCompactPicker) {
                          pickerOk = document.querySelector('[role="dialog"][aria-label="选择模型与推理等级"]') !== null;
                        } else {
                          pickerOk = document.querySelector('[role="menu"]') !== null;
                        }
                        if (document.documentElement.scrollWidth > window.innerWidth) routeOverflows.push('picker');
                        window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
                        await sleep(40);
                      }

                      // 2) Goals / Memory / Usage / Automation boards
                      for (const [k, label] of [['2', 'goals'], ['3', 'memory'], ['4', 'usage'], ['5', 'automation']]) {
                        sendShortcut(k);
                        await sleep(90);
                        if (document.documentElement.scrollWidth > window.innerWidth) routeOverflows.push(label);
                        if (label === 'memory') {
                          const isShort = document.documentElement.dataset.shortViewport === 'true';
                          const wheel = document.querySelector('[aria-label*="记忆时间轮"]');
                          const flat = document.querySelector('[aria-label="记忆时间轴"]');
                          if (isShort && !flat) routeOverflows.push('memory-short-no-flat');
                          if (!isShort && !wheel) routeOverflows.push('memory-portrait-no-wheel');
                        }
                      }

                      // 3) Settings (all 15 sections; ListRow renders div.cursor-pointer)
                      sendShortcut(',');
                      await sleep(80);
                      if (document.documentElement.scrollWidth > window.innerWidth) routeOverflows.push('settings-home');
                      const masterNav = document.querySelector('nav[aria-label="设置分区"]');
                      const hasMasterNav = masterNav !== null && masterNav.getBoundingClientRect().width >= 200;
                      let settingsVisited = 0;
                      if (hasMasterNav && masterNav) {
                        const rows = masterNav.querySelectorAll('section > div > div.cursor-pointer');
                        for (let i = 0; i < rows.length; i++) {
                          rows[i].click();
                          settingsVisited += 1;
                          await sleep(50);
                          if (document.documentElement.scrollWidth > window.innerWidth) {
                            routeOverflows.push('settings-master-' + i);
                          }
                        }
                      } else {
                        const count = document.querySelectorAll('main section > div > div.cursor-pointer').length;
                        for (let i = 0; i < count; i++) {
                          const curRows = document.querySelectorAll('main section > div > div.cursor-pointer');
                          if (!curRows[i]) break;
                          curRows[i].click();
                          settingsVisited += 1;
                          await sleep(50);
                          if (document.documentElement.scrollWidth > window.innerWidth) {
                            routeOverflows.push('settings-detail-' + i);
                          }
                          const backBtn = document.querySelector('button[aria-label="返回设置清单"]');
                          if (backBtn) {
                            backBtn.click();
                            await sleep(40);
                          }
                        }
                      }

                      // 4) Cmd+K global search modal
                      sendShortcut('k');
                      await sleep(80);
                      const dlg = document.querySelector('[role="dialog"][aria-label="搜索会话"]');
                      const dlgRect = dlg ? dlg.getBoundingClientRect() : null;
                      const dlgFits = dlgRect !== null && dlgRect.bottom <= window.innerHeight + 1 && dlgRect.right <= window.innerWidth + 1;
                      if (!dlgFits || document.documentElement.scrollWidth > window.innerWidth) routeOverflows.push('search-modal');

                      return { pickerOk, hasMasterNav, settingsVisited, dlgFits, routeOverflows };
                    })()
                    """
                    inter = cdp.call(
                        "Runtime.evaluate",
                        {"expression": interact_js, "awaitPromise": True, "returnByValue": True},
                    )
                    iv = inter.get("result", {}).get("value", {})
                    if not iv.get("pickerOk"):
                        failures.append(f"{vp['name']}[{theme}]: picker interaction failed: {iv}")
                    if iv.get("settingsVisited") != 15:
                        failures.append(f"{vp['name']}[{theme}]: expected 15 settings sections visited, got {iv.get('settingsVisited')}")
                    if iv.get("routeOverflows"):
                        failures.append(f"{vp['name']}[{theme}]: route overflows/checks failed: {iv['routeOverflows']}")
                    if vp["expectClass"] == "expanded" and not iv.get("hasMasterNav"):
                        failures.append(f"{vp['name']}[{theme}]: settings master-detail nav missing")
                    if not iv.get("dlgFits"):
                        failures.append(f"{vp['name']}[{theme}]: Cmd+K session search modal overflow or missing: {iv}")
                    search_shot = cdp.call("Page.captureScreenshot", {"format": "png"})
                    (SHOT_DIR / f"{vp['name']}-{theme}-search.png").write_bytes(base64.b64decode(search_shot["data"]))

                    # Session detail + metrics modal + Split Inspector vs Bottom Sheet audit
                    if vp["name"] in {"phone-main-393", "phone-landscape-844", "tablet-land-1194"}:
                        session_js = r"""
                        (async () => {
                          const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
                          const sessionBtn = Array.from(document.querySelectorAll('[role="dialog"][aria-label="搜索会话"] button')).find((b) => (b.textContent || '').includes('Axon Mobile UI'));
                          if (!sessionBtn) return { entered: false };
                          sessionBtn.click();
                          await sleep(160);
                          const sessionOverflow = document.documentElement.scrollWidth > window.innerWidth;
                          const isShort = document.documentElement.dataset.shortViewport === 'true';
                          const isExpanded = document.documentElement.dataset.layoutClass === 'expanded';

                          const codeCopyBtn = document.querySelector('button[aria-label="复制代码"]');
                          let codeCopyOk = false;
                          if (codeCopyBtn) {
                            const r = codeCopyBtn.getBoundingClientRect();
                            if (r.width > 0 && r.height > 0 && getComputedStyle(codeCopyBtn).display !== 'none') {
                              codeCopyBtn.click();
                              await sleep(40);
                              codeCopyOk =
                                window.__axonLastClipboardText === 'ping -n 3 10.99.0.1' &&
                                document.querySelector('button[aria-label="已复制代码"]') !== null;
                            }
                          }

                          const proseCopyBtn = document.querySelector('button[aria-label="复制正文"]');
                          let proseCopyOk = false;
                          if (proseCopyBtn) {
                            const r = proseCopyBtn.getBoundingClientRect();
                            if (r.width > 0 && r.height > 0 && getComputedStyle(proseCopyBtn).display !== 'none') {
                              proseCopyBtn.click();
                              await sleep(40);
                              proseCopyOk =
                                typeof window.__axonLastClipboardText === 'string' &&
                                window.__axonLastClipboardText.includes('已为手机、折叠屏与平板横屏完成五态自适应与右侧停靠面板验证。') &&
                                window.__axonLastClipboardText.includes('ping -n 3 10.99.0.1') &&
                                document.querySelector('button[aria-label="已复制正文"]') !== null;
                            }
                          }

                          const downloadHiddenOk = document.querySelector('button[aria-label="下载为 Markdown 文件"]') === null;
                          const topMetricsBtn = document.querySelector('header button[aria-label="指标详情"]');
                          const barMetricsBtn = Array.from(document.querySelectorAll('main button')).find((b) => (b.textContent || '').includes('指标详情') && !b.closest('header'));
                          let metricsModalOk = false;
                          const triggerMetrics = isShort ? topMetricsBtn : barMetricsBtn;
                          if (triggerMetrics) {
                            triggerMetrics.click();
                            await sleep(80);
                            const mDlg = document.querySelector('[role="dialog"][aria-label="会话运行指标"]');
                            metricsModalOk = mDlg !== null && document.documentElement.scrollWidth <= window.innerWidth;
                            window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
                            await sleep(50);
                          }

                          let inspectorOk = true;
                          let dockW = 0;
                          let stageW = 0;
                          if (!isShort) {
                            const jobsBtn = document.querySelector('header button[aria-label="后台任务"]');
                            if (!jobsBtn) {
                              inspectorOk = false;
                            } else {
                              jobsBtn.click();
                              await sleep(100);
                              if (isExpanded) {
                                const dock = document.querySelector('[role="complementary"][aria-label="后台任务"]');
                                const stage = document.querySelector('[data-conversation-stage="content"]');
                                dockW = dock ? Math.round(dock.getBoundingClientRect().width) : 0;
                                stageW = stage ? Math.round(stage.getBoundingClientRect().width) : 0;
                                inspectorOk = dock !== null && dockW >= 340 && stageW >= 400 && document.documentElement.scrollWidth <= window.innerWidth;
                              } else {
                                const sheet = document.querySelector('[role="dialog"][aria-label="后台任务"]');
                                inspectorOk = sheet !== null && document.documentElement.scrollWidth <= window.innerWidth;
                              }
                            }
                          }
                          return {
                            entered: true,
                            sessionOverflow,
                            codeCopyOk,
                            proseCopyOk,
                            downloadHiddenOk,
                            shortOk: isShort ? (topMetricsBtn !== null && barMetricsBtn === undefined) : (barMetricsBtn !== undefined),
                            metricsModalOk,
                            inspectorOk,
                            dockW,
                            stageW,
                          };
                        })()
                        """
                        sv_res = cdp.call(
                            "Runtime.evaluate",
                            {"expression": session_js, "awaitPromise": True, "returnByValue": True},
                        )
                        sv = sv_res.get("result", {}).get("value", {})
                        if (
                            not sv.get("entered")
                            or sv.get("sessionOverflow")
                            or not sv.get("codeCopyOk")
                            or not sv.get("proseCopyOk")
                            or not sv.get("downloadHiddenOk")
                            or not sv.get("shortOk")
                            or not sv.get("metricsModalOk")
                            or not sv.get("inspectorOk")
                        ):
                            failures.append(f"{vp['name']}[{theme}]: session detail / split inspector failed: {sv}")
                        elif vp["name"] == "tablet-land-1194":
                            insp_shot = cdp.call("Page.captureScreenshot", {"format": "png"})
                            (SHOT_DIR / f"{vp['name']}-{theme}-inspector.png").write_bytes(base64.b64decode(insp_shot["data"]))
                        # Re-open search modal so step 5 finds expected state cleanly
                        cdp.call(
                            "Runtime.evaluate",
                            {"expression": "window.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true }));"},
                        )
                        time.sleep(0.08)

                    connect_js = r"""
                    (async () => {
                      const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
                      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
                      await sleep(40);
                      window.dispatchEvent(new KeyboardEvent('keydown', { key: ',', ctrlKey: true, bubbles: true }));
                      await sleep(60);
                      await sleep(80);
                      const rowsSel = 'main span, main div, main p';
                      const connRow = Array.from(document.querySelectorAll(rowsSel)).find((el) => el.children.length === 0 && (el.textContent || '').trim() === '连接');
                      if (connRow) {
                        connRow.click();
                        await sleep(120);
                      }
                      const addBtn = Array.from(document.querySelectorAll('button')).find((b) => (b.textContent || '').includes('添加或配对主机'));
                      if (!addBtn) {
                        return {
                          connectFound: false,
                          connectOk: false,
                          rowFound: connRow !== undefined,
                          buttons: Array.from(document.querySelectorAll('main button')).slice(0, 12).map((b) => (b.textContent || b.getAttribute('aria-label') || '').trim().slice(0, 16)),
                        };
                      }
                      addBtn.click();
                      await sleep(60);
                      return {
                        connectFound: true,
                        connectOk: document.documentElement.scrollWidth <= window.innerWidth,
                      };
                    })()
                    """
                    conn = cdp.call(
                        "Runtime.evaluate",
                        {"expression": connect_js, "awaitPromise": True, "returnByValue": True},
                    )
                    cv = conn.get("result", {}).get("value", {})
                    if not cv.get("connectFound") or not cv.get("connectOk"):
                        failures.append(f"{vp['name']}[{theme}]: connect onboarding check failed: {cv}")

                for ev in cdp.events:
                    if ev.get("method") == "Runtime.exceptionThrown":
                        failures.append(f"{vp['name']}[{theme}]: runtime exception: {ev}")
                    elif (
                        ev.get("method") == "Runtime.consoleAPICalled"
                        and ev.get("params", {}).get("type") == "error"
                    ):
                        failures.append(f"{vp['name']}[{theme}]: console.error: {ev}")

                checked_count += 1
                print(
                    f"OK: {vp['name']}[{theme}] class={val['layoutClass']} ultra={val['ultraCompact']} "
                    f"short={val['shortViewport']} overflow=0/{val['innerW']}px ime={val['imeOk']}"
                )

        if failures:
            for item in failures:
                print(f"ERR: {item}", file=sys.stderr)
            return 1

        print(f"OK: {checked_count} viewport-theme audits passed; screenshots={SHOT_DIR}")
        return 0
    finally:
        if cdp is not None:
            cdp.close()
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
        httpd.shutdown()
        httpd.server_close()
        shutil.rmtree(user_data_dir, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(run_audit())
