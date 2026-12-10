import test from 'node:test';
import assert from 'node:assert/strict';
import { conversationReducer } from '../src/conversation/transcript/reducer.ts';
import { INITIAL_CONVERSATION } from '../src/conversation/transcript/state.ts';

/*
 * 失败路由的回归：三种入口都必须落成同一张失败卡。
 *
 * 真机上曾经出现两处走样：`turn_completed(status=failed)` 把后端的失败结论当正文渲染，
 * 于是一整段 JSON 直接铺在对话里；运行时失败事件则只落一条没有归因的提示。
 */

const NOW = 1_700_000_000_000;

function openTurn() {
    return conversationReducer(INITIAL_CONVERSATION, { type: 'open-turn', turnId: 't1', nowMs: NOW });
}

function frames(state, frames) {
    return conversationReducer(state, { type: 'frames', nowMs: NOW + 1_000, frames });
}

function failureCells(state) {
    return state.turns.flatMap((turn) => turn.cells).filter((cell) => cell.role === 'failure');
}

test('失败终态渲染成失败卡而不是把回执铺成正文', () => {
    const payload = {
        response:
            '本轮执行未完成：{"code":"UNKNOWN_FIELD","message":"未知请求字段：reasoning_summary","data":{"field":"reasoning_summary"},"traceId":"trace_1"}；reason=provider_streaming_runner:provider_error（runtime_failed）',
        status: 'failed',
    };
    const state = frames(openTurn(), [
        {
            kind: 'frame',
            subscribeId: 'interaction:i1',
            eventType: 'turn_completed',
            payloadJson: JSON.stringify(payload),
        },
    ]);

    const cards = failureCells(state);
    assert.equal(cards.length, 1);
    assert.equal(cards[0].report.code, 'UNKNOWN_FIELD');
    assert.equal(cards[0].report.reason, '未知请求字段：reasoning_summary');
    assert.equal(cards[0].text.length > 0, true, '原始回执保留给展开查看');

    const assistant = state.turns
        .flatMap((turn) => turn.cells)
        .filter((cell) => cell.role === 'assistant');
    assert.deepEqual(assistant, [], '失败结论不再作为助手正文出现');
});

test('终态载荷里的结构化失败优先于正文解读', () => {
    const payload = {
        response: '本轮执行未完成：上游返回 503',
        status: 'failed',
        failure: {
            category: 'provider_transport',
            code: 'upstream_503',
            redactedMessage: '上游返回 503',
            httpStatus: 503,
            retryable: true,
        },
    };
    const state = frames(openTurn(), [
        {
            kind: 'frame',
            subscribeId: 'interaction:i1',
            eventType: 'turn_completed',
            payloadJson: JSON.stringify(payload),
        },
    ]);

    const cards = failureCells(state);
    assert.equal(cards.length, 1);
    assert.equal(cards[0].report.code, 'upstream_503');
    assert.equal(cards[0].report.httpStatus, 503);
    assert.equal(cards[0].report.retryable, true);
});

test('运行时失败事件同样落成失败卡', () => {
    const state = frames(openTurn(), [
        {
            kind: 'frame',
            subscribeId: 'interaction:i1',
            eventType: 'wire_event',
            payloadJson: JSON.stringify({
                eventId: 'evt-1',
                kind: {
                    type: 'runtimeError',
                    payload: {
                        category: 'provider_transport',
                        code: 'invalid_parameter',
                        redactedMessage: 'Image too small (area=64px)',
                        httpStatus: 400,
                        retryable: true,
                        timestamp: 1,
                    },
                },
            }),
        },
    ]);

    const cards = failureCells(state);
    assert.equal(cards.length >= 1, true, '运行时失败必须有卡片');
    const report = cards[cards.length - 1].report;
    assert.ok(report !== null);
    assert.equal(report.code, 'invalid_parameter');
    assert.equal(report.httpStatus, 400);
});

test('解读不出结构的失败仍然原样显示，不丢信息', () => {
    const state = frames(openTurn(), [
        {
            kind: 'frame',
            subscribeId: 'interaction:i1',
            eventType: 'turn_completed',
            payloadJson: JSON.stringify({ response: '本轮执行未完成：网络不可达', status: 'failed' }),
        },
    ]);

    assert.equal(failureCells(state).length, 0);
    const assistant = state.turns
        .flatMap((turn) => turn.cells)
        .filter((cell) => cell.role === 'assistant')
        .map((cell) => cell.text);
    assert.equal(assistant.includes('本轮执行未完成：网络不可达'), true);
});

/**
 * 真机样本：运行侧把上下文溢出的原始失败说明连同 Rust Debug 外壳写进了正文。
 */
const TRANSPORT_DEBUG =
    '本轮执行未完成： 全部 1 个渠道均失败，最后错误： Provider(Transport { message: "provider_code=context_window_exceeded; {\\"error\\": {\\"code\\":400,\\"message\\":\\"The input token count exceeds the maximum number of tokens allowed (1048576); input token count: 1314469.\\",\\"status\\":\\"INVALID_ARGUMENT\\"}}", http_status: Some(400), provider_event_type: None, upstream_request_id: None });; 上下文超出后未能替换窗口，放弃重试（maxOverflowRetries=1） (runtime_failed)';

test('RunLifecycle 抢先收口后，turn_completed 仍补齐失败卡并清掉正文回声', () => {
    const state = frames(openTurn(), [
        {
            kind: 'frame',
            subscribeId: 'interaction:i1',
            eventType: 'wire_event',
            payloadJson: JSON.stringify({
                eventId: 'assistant-final',
                recordedAtMs: NOW + 500,
                kind: {
                    type: 'assistantMessage',
                    payload: {
                        partId: 'assistant:daemon-primary',
                        messageId: 'assistant-message-final',
                        content: TRANSPORT_DEBUG,
                        delta: false,
                    },
                },
            }),
        },
        {
            kind: 'frame',
            subscribeId: 'interaction:i1',
            eventType: 'wire_event',
            payloadJson: JSON.stringify({
                eventId: 'run-failed',
                recordedAtMs: NOW + 600,
                kind: {
                    type: 'turnLifecycle',
                    payload: {
                        partId: 'lifecycle:run',
                        turnId: 'run',
                        phase: 'regularTurn',
                        status: 'failed',
                        title: 'Run failed',
                        kind: 'RunLifecycle',
                        summary: 'failed',
                    },
                },
            }),
        },
        {
            kind: 'frame',
            subscribeId: 'interaction:i1',
            eventType: 'turn_completed',
            payloadJson: JSON.stringify({
                response: TRANSPORT_DEBUG,
                status: 'failed',
                failure: {
                    category: 'runtime',
                    code: 'runtime_failed',
                    redactedMessage: TRANSPORT_DEBUG,
                    retryable: false,
                },
            }),
        },
    ]);

    const cards = failureCells(state);
    assert.equal(cards.length, 1, '失败卡必须补上，不能只剩正文');
    assert.equal(cards[0].report.code, 'context_window_exceeded');
    assert.equal(cards[0].report.category, 'provider_transport');
    assert.equal(cards[0].report.httpStatus, 400);
    assert.equal(cards[0].report.reason, '输入 1,314,469 tokens，超过窗口上限 1,048,576 tokens。');

    const assistant = state.turns
        .flatMap((turn) => turn.cells)
        .filter((cell) => cell.role === 'assistant');
    assert.deepEqual(assistant, [], '失败结论不再作为助手正文重复渲染');
});

test('没有结构化 failure 时，正文里的 Debug 原文自己解成失败卡', () => {
    const state = frames(openTurn(), [
        {
            kind: 'frame',
            subscribeId: 'interaction:i1',
            eventType: 'turn_completed',
            payloadJson: JSON.stringify({ response: TRANSPORT_DEBUG, status: 'failed' }),
        },
    ]);

    const cards = failureCells(state);
    assert.equal(cards.length, 1);
    assert.equal(cards[0].report.code, 'context_window_exceeded');
    assert.equal(cards[0].report.httpStatus, 400);
    const assistant = state.turns
        .flatMap((turn) => turn.cells)
        .filter((cell) => cell.role === 'assistant');
    assert.deepEqual(assistant, []);
});
