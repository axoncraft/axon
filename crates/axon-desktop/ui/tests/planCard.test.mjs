/*
 * 时间线上的计划单元。
 *
 * 它此前整块返回 null：过程里「更新过计划」这件事在正文中彻底不可见，而设计系统
 * 写的是「某一次 update_plan 的原子记录，默认收起成一行计数摘要」。这里钉住两件事：
 * 计数摘要的口径，以及默认收起时步骤明细不上屏。
 */

import React from 'react';
import test from 'node:test';
import assert from 'node:assert/strict';
import { renderToStaticMarkup } from 'react-dom/server';
import { PlanCard, planSummary } from '../src/components/conversation/PlanCard.tsx';
import { PlanDock } from '../src/components/conversation/PlanDock.tsx';
import { planSettled, planStepKind } from '../src/conversation/planStatus.ts';

const STEPS = [
  { step: '读设计系统', status: 'completed' },
  { step: '改输入坞', status: 'running' },
  { step: '补测试', status: 'pending' },
];

test('计数摘要只列非零项，用中点连接', () => {
  assert.equal(planSummary(STEPS), '1 已完成 · 1 进行中 · 1 待处理');
  assert.equal(planSummary([{ step: 'a', status: 'completed' }]), '1 已完成');
  assert.equal(planSummary([]), '');
});

test('全是待处理时摘要照样成立', () => {
  assert.equal(
    planSummary([
      { step: 'a', status: 'pending' },
      { step: 'b', status: 'pending' },
    ]),
    '2 待处理',
  );
});

test('默认收起：只留一行计数摘要，步骤明细不上屏', () => {
  const html = renderToStaticMarkup(
    React.createElement(PlanCard, { title: '计划整理', steps: STEPS, defaultOpen: false }),
  );
  assert.match(html, /计划整理/);
  assert.match(html, /1 已完成/);
  assert.doesNotMatch(html, /读设计系统/, '收起时不该把步骤明细画出来');
});

test('展开后才出现步骤明细', () => {
    const html = renderToStaticMarkup(
        React.createElement(PlanCard, { title: '计划整理', steps: STEPS, defaultOpen: true }),
    );
    assert.match(html, /读设计系统/);
    assert.match(html, /补测试/);
});

test('计划全部完成才算收口：仍有未完成步骤时保持可见', () => {
    assert.equal(
        planSettled([
            { step: 'a', status: 'completed' },
            { step: 'b', status: 'completed' },
        ]),
        true,
    );
    assert.equal(
        planSettled([
            { step: 'a', status: 'completed' },
            { step: 'b', status: 'in_progress' },
        ]),
        false,
    );
    assert.equal(planSettled([{ step: 'a', status: 'pending' }]), false);
    assert.equal(planSettled([]), false, '空计划不属于收口，调用方本就按空计划不渲染');
});

test('步骤状态归一：与 Rust 侧共用同一张别名表', () => {
    // 与 AgentTuiPlanStatus::from_raw 同源：同一份状态字符串三端必须给出同一个结论。
    const kindOf = (status) => planStepKind(status);
    for (const status of ['completed', 'complete', 'success', 'passed']) {
        assert.equal(kindOf(status), 'completed', `${status} 应归为完成`);
    }
    for (const status of ['running', 'in_progress', 'active']) {
        assert.equal(kindOf(status), 'running', `${status} 应归为进行中`);
    }
    for (const status of ['failed', 'error', 'blocked']) {
        assert.equal(kindOf(status), 'failed', `${status} 应归为失败`);
    }
    for (const status of ['skipped', 'cancelled', 'canceled']) {
        assert.equal(kindOf(status), 'skipped', `${status} 应归为已跳过`);
    }
    assert.equal(kindOf('whatever'), 'pending', '来源未识别的状态按待处理兜底');
});

test('计划坞只看步骤状态：全部完成后整块退场，未完成时照常显示', () => {
    const dock = (lastStatus) => renderToStaticMarkup(
        React.createElement(PlanDock, {
            plan: {
                title: '整理文档',
                steps: [
                    { step: '审计现状', status: 'completed' },
                    { step: '改写章节', status: lastStatus },
                ],
            },
        }),
    );

    assert.equal(dock('completed'), '', '全部完成后计划坞不再占位');
    assert.match(dock('in_progress'), /计划/, '还有步骤没收口时计划坞照常显示');
});
