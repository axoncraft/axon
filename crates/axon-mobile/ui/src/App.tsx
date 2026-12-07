import React, { useEffect, useRef, useState } from 'react';
import {
  ensureConnectionLoaded,
  retryProbe,
  useConnectionFact,
} from '@axon/ui-core/connectionState';
import { currentTheme } from '@axon/ui-core/theme';
import { LoadingState } from '@axon/ui-core/components/ui/surfaces';
import {
  registerBackHandler,
  shouldSuppressContextMenu,
  syncSystemBars,
} from './layout/nativeBridge';
import { MobileConnectPanel } from './components/MobileConnectPanel';
import { MobileWorkspaceHome } from './components/MobileWorkspaceHome';
import { useViewportInsets } from './layout/useViewportInsets';
import { useViewportState } from './layout/windowClass';

/** Axon 移动端根视图：屏蔽非正文 Web 右键菜单、同步系统栏极性、拦截返回键。 */
export const App: React.FC = () => {
  const fact = useConnectionFact();
  const viewportState = useViewportState();
  const viewportInsets = useViewportInsets();
  const windowClass = viewportState.windowClass;
  const [connectViewOpen, setConnectViewOpen] = useState(false);
  const autoProbedRef = useRef(false);

  useEffect(() => {
    ensureConnectionLoaded();
    syncSystemBars(currentTheme() === 'obsidian');
  }, []);

  useEffect(() => {
    if (
      fact.snapshot !== null &&
      fact.snapshot.profiles.length > 0 &&
      fact.snapshot.activeId !== null &&
      fact.snapshot.health.dot === 'idle' &&
      !fact.busy &&
      !autoProbedRef.current
    ) {
      autoProbedRef.current = true;
      void retryProbe();
    }
  }, [fact.snapshot, fact.busy]);

  useEffect(() => {
    if (!connectViewOpen) {
      return;
    }
    return registerBackHandler(() => {
      setConnectViewOpen(false);
      return true;
    });
  }, [connectViewOpen]);

  const handleRootContextMenu = (event: React.MouseEvent<HTMLDivElement>): void => {
    const target = event.target as HTMLElement | null;
    const tag = target?.tagName ?? '';
    const insideSelectable =
      target?.closest("pre, code, [data-selectable='true'], .selectable-text, [data-copyable]") !== null;
    if (shouldSuppressContextMenu(tag, insideSelectable)) {
      event.preventDefault();
    }
  };

  if (fact.snapshot === null && fact.busy) {
    return (
      <div
        onContextMenu={handleRootContextMenu}
        className="flex-1 min-h-0 flex items-center justify-center bg-canvas"
      >
        <LoadingState label="正在初始化移动端运行态" />
      </div>
    );
  }

  const needsOnboarding =
    fact.snapshot !== null &&
    fact.snapshot.needsOnboarding &&
    fact.snapshot.profiles.length === 0;

  return (
    <div onContextMenu={handleRootContextMenu} className="flex-1 min-h-0 flex flex-col">
      {needsOnboarding || connectViewOpen ? (
        <MobileConnectPanel
          onboardingMode={needsOnboarding}
          onDone={() => {
            setConnectViewOpen(false);
            void retryProbe();
          }}
          onCancel={
            needsOnboarding
              ? undefined
              : () => {
                  setConnectViewOpen(false);
                }
          }
        />
      ) : (
        <MobileWorkspaceHome
          fact={fact}
          windowClass={windowClass}
          viewportState={viewportState}
          viewportInsets={viewportInsets}
          onOpenConnect={() => setConnectViewOpen(true)}
        />
      )}
    </div>
  );
};
