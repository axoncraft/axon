import test from 'node:test';
import assert from 'node:assert/strict';
import { turnWindow } from '../src/components/conversation/turnWindow.ts';
import { emptyTurn } from '../src/conversation/transcript/turns.ts';

/*
 * 正文窗口按轮次切：这是渲染边界的基础，因此这里把它的三条口径固定下来。
 */

/** 造一轮：按给定单元数铺出占位单元。 */
function turnOf(id, cellCount) {
    const turn = emptyTurn(id, 0);
    return {
        ...turn,
        status: 'completed',
        cells: Array.from({ length: cellCount }, (_, index) => ({
            id: `${id}:${index}`,
            role: 'assistant',
            text: `第 ${index} 格`,
            streaming: false,
            atMs: null,
        })),
    };
}

test('预算之内整轮保留，顺序仍由早到晚', () => {
    const turns = [turnOf('a', 3), turnOf('b', 4)];
    const window = turnWindow(turns, 10);
    assert.equal(window.hiddenCells, 0);
    assert.deepEqual(
        window.turns.map((entry) => entry.turn.id),
        ['a', 'b'],
    );
    assert.deepEqual(
        window.turns.map((entry) => entry.hiddenCells),
        [0, 0],
    );
});

test('预算不足时从最早一轮折起，最新一轮始终完整可见', () => {
    const turns = [turnOf('a', 5), turnOf('b', 5), turnOf('c', 5)];
    const window = turnWindow(turns, 7);
    assert.deepEqual(
        window.turns.map((entry) => entry.turn.id),
        ['b', 'c'],
        '最早的一轮整块折掉',
    );
    assert.equal(window.hiddenCells, 8, '折掉 a 的 5 格与 b 的前 3 格');
    assert.deepEqual(
        window.turns.map((entry) => entry.hiddenCells),
        [3, 0],
        '只有跨在边界上的那一轮折前导单元',
    );
});

test('大轮次不会被整块折掉：预算够就保留它的最新部分', () => {
    const turns = [turnOf('huge', 120)];
    const window = turnWindow(turns, 40);
    assert.equal(window.turns.length, 1);
    assert.equal(window.turns[0].hiddenCells, 80);
    assert.equal(
        window.turns[0].turn.cells.length - window.turns[0].hiddenCells,
        40,
        '窗口内应恰好保留预算数量的单元',
    );
});

test('预算为零时不保留任何单元', () => {
    const turns = [turnOf('a', 2), turnOf('b', 3)];
    const window = turnWindow(turns, 0);
    assert.equal(window.turns.length, 0);
    assert.equal(window.hiddenCells, 5);
});

test('时间线保持连续后缀，绝不跳过未折叠轮去保留更早的折叠轮', () => {
    const olderFolded = { ...turnOf('folded-old', 3), folded: true };
    const middlePlain = turnOf('plain-mid', 6);
    const latest = turnOf('latest', 5);
    const window = turnWindow([olderFolded, middlePlain, latest], 7);
    assert.deepEqual(
        window.turns.map((entry) => entry.turn.id),
        ['plain-mid', 'latest'],
        'plain-mid 在边界处截断，不应跳过它去保留更早的 folded-old',
    );
    assert.equal(window.hiddenCells, 7, 'plain-mid 折 4 格 + folded-old 的 3 格');
});

test('最新一轮过程行较多时按折叠行代价计预算，不把前面对话挤出窗口', () => {
    const olderPlain = turnOf('plain-1', 4);
    const hugeProcessLatest = {
        ...emptyTurn('latest-tools', 0),
        status: 'completed',
        cells: [
            { id: 'u', role: 'user', text: '查一下', atMs: null, attachments: [] },
            ...Array.from({ length: 260 }, (_, idx) => ({
                id: `tool:${idx}`,
                role: 'tool',
                toolName: 'read_file',
                toolKind: 'read_file',
                command: '',
                arguments: '',
                intent: '',
                status: 'completed',
                summary: '',
                output: '',
                durationMs: null,
                startedAtMs: null,
                exitCode: null,
                jobId: null,
                jobStatus: null,
                fullOutputAvailable: false,
                filesystemWritePerformed: false,
                editPath: null,
                added: 0,
                removed: 0,
                diff: null,
            })),
            { id: 'a', role: 'assistant', text: '结论', streaming: false, atMs: null },
        ],
    };
    const window = turnWindow([olderPlain, hugeProcessLatest], 240);
    assert.deepEqual(
        window.turns.map((entry) => entry.turn.id),
        ['plain-1', 'latest-tools'],
    );
    assert.equal(window.hiddenCells, 0);
});

test('传入更大 turnLimit 时可逐步展开超出默认 120 轮的折叠历史', () => {
    const turns = Array.from({ length: 140 }, (_, idx) => ({
        ...turnOf(`f-${idx}`, 2),
        folded: true,
    }));
    const initial = turnWindow(turns, 240);
    assert.equal(initial.turns.length, 120);
    assert.equal(initial.hiddenCells, 40);
    const expanded = turnWindow(turns, 480, 160);
    assert.equal(expanded.turns.length, 140);
    assert.equal(expanded.hiddenCells, 0);
});
