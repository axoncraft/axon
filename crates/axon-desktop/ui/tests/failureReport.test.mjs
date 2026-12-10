import test from 'node:test';
import assert from 'node:assert/strict';
import {
    enrichFailureReport,
    failureHeadline,
    failureReason,
    failureReportFromPayload,
    failureReportFromRuntimeFailure,
    parseFailureReport,
} from '../src/conversation/failureReport.ts';

/** 生产同形：自然语言前缀 + run_failed 载荷（真机上就是这条把界面刷成了 JSON）。 */
const PREFIX = '本轮执行未完成：Provider turn 执行失败，退出码 1：';
const FULL = `${PREFIX}{"event":"run_failed","status":"failed","sessionId":"3a2b26ed","provider":"longcat","model":"LongCat-2.5-Preview","httpStatus":400,"content":null,"failure":{"category":"provider_transport","code":"invalid_parameter","providerProtocol":"anthropic","redactedMessage":"Image too small (area=64px), minimum required area: >256px","httpStatus":400,"retryable":true,"replaySafe":true,"attemptCount":1}}`;
/** 真机上这条载荷被 CLI 截断到 600 字符，整段 JSON 已不可解析。 */
const TRUNCATED = `${FULL.slice(0, 600)}...`;

test('完整载荷给出结论、类别与可重试', () => {
    const report = parseFailureReport(FULL);
    assert.ok(report !== null);
    assert.equal(report.reason, 'Image too small (area=64px), minimum required area: >256px');
    assert.equal(report.code, 'invalid_parameter');
    assert.equal(report.category, 'provider_transport');
    assert.equal(report.provider, 'longcat');
    assert.equal(report.model, 'LongCat-2.5-Preview');
    assert.equal(report.httpStatus, 400);
    assert.equal(report.retryable, true);
    assert.equal(failureHeadline(report), '请求未被供应商接受');
});

test('被截断的载荷仍然解出同样的事实，而不是把半截 JSON 甩给用户', () => {
    assert.throws(() => JSON.parse(TRUNCATED.slice(TRUNCATED.indexOf('{'))), '这条用例必须是真截断');
    const report = parseFailureReport(TRUNCATED);
    assert.ok(report !== null);
    assert.equal(report.reason, 'Image too small (area=64px), minimum required area: >256px');
    assert.equal(report.code, 'invalid_parameter');
    assert.equal(report.provider, 'longcat');
    assert.equal(report.model, 'LongCat-2.5-Preview');
    assert.equal(report.httpStatus, 400);
    assert.equal(report.retryable, true);
    assert.equal(report.raw.length > 0, true, '原始回执保留给展开查看');
});

test('终态载荷里的结构化失败优先于文本解析', () => {
    const report = failureReportFromPayload({
        provider: 'longcat',
        model: 'LongCat-2.5-Preview',
        failure: {
            category: 'provider_transport',
            code: 'invalid_parameter',
            redactedMessage: '图片过小',
            httpStatus: 400,
            retryable: true,
        },
    });
    assert.ok(report !== null);
    assert.equal(report.reason, '图片过小');
    assert.equal(report.retryable, true);
    assert.equal(report.raw, '', '结构化来源没有原始文本可展开');
});

test('不是失败回执的正文不产生卡片', () => {
    assert.equal(parseFailureReport('收到'), null);
    assert.equal(parseFailureReport(''), null);
    assert.equal(parseFailureReport('用时 8s · {这不是失败载荷}'), null);
    assert.equal(failureReportFromPayload({ response: '收到' }), null);
    assert.equal(failureReportFromPayload(null), null);
});

test('认不出的错误码回落到通用标题', () => {
    assert.equal(failureHeadline({
        reason: 'something', category: 'provider', code: 'weird_code',
        provider: '', model: '', httpStatus: null, retryable: false, raw: '',
    }), '本轮执行未完成');
});

test('供应商错误信封直接解出结论与错误码', () => {
    const report = parseFailureReport(
        '本轮执行未完成：{"code":"UNKNOWN_FIELD","message":"未知请求字段：reasoning_summary","data":{"field":"reasoning_summary"},"traceId":"trace_6aa19ae6"}；reason=provider_streaming_runner:provider_error（runtime_failed）',
    );
    assert.ok(report !== null);
    assert.equal(report.reason, '未知请求字段：reasoning_summary');
    assert.equal(report.code, 'UNKNOWN_FIELD');
    assert.equal(failureHeadline(report), '请求字段不被供应商接受');
});

test('运行时失败事件映射成同一张卡的字段', () => {
    const report = failureReportFromRuntimeFailure({
        category: 'provider_transport',
        code: 'upstream_503',
        redactedMessage: '上游返回 503',
        httpStatus: 503,
        retryable: true,
    });
    assert.ok(report !== null);
    assert.equal(report.reason, '上游返回 503');
    assert.equal(report.httpStatus, 503);
    assert.equal(report.retryable, true);
    assert.equal(failureHeadline(report), '供应商请求失败');
    assert.equal(failureReportFromRuntimeFailure({}), null);
});

test('错误码到标题的映射覆盖各家族，认不出时回落到通用标题', () => {
    const headline = (code) =>
        failureHeadline({
            reason: 'x', category: '', code, provider: '', model: '', httpStatus: null, retryable: false, raw: '',
        });
    assert.equal(headline('unknown_field'), '请求字段不被供应商接受');
    assert.equal(headline('context_length_exceeded'), '上下文超出窗口');
    assert.equal(headline('rate_limit_exceeded'), '供应商限流');
    assert.equal(headline('insufficient_quota'), '供应商额度不足');
    assert.equal(headline('authentication_error'), '凭据无效');
    assert.equal(headline('permission_denied'), '凭据权限不足');
    assert.equal(headline('request_timeout'), '供应商响应超时');
    assert.equal(headline('internal_error'), '供应商内部错误');
    assert.equal(headline('image_too_small'), '图片不符合供应商要求');
    assert.equal(headline('model_not_found'), '模型不可用');
    assert.equal(headline('weird_code'), '本轮执行未完成');
});

test('上游按地区拒绝服务时给中文结论，而不是让英文原文当标题', () => {
    // 真机样本：Gemini 经中转渠道回的 400，code 是通用失败码，只有 message 有信息。
    const report = parseFailureReport(
        '本轮执行未完成：{"category":"provider_transport","code":"runtime_failed","redactedMessage":"User location is not supported for the API use.","httpStatus":400,"retryable":false}',
    );
    assert.ok(report !== null);
    assert.equal(report.code, 'runtime_failed');
    assert.equal(failureHeadline(report), '该渠道不支持当前地区');

    // 同义文案与其它写法也认，避免换个中转渠道就退回英文标题。
    for (const reason of [
        'The model is not available in your country.',
        'unsupported region',
    ]) {
        assert.equal(
            failureHeadline({
                reason,
                category: 'provider_transport',
                code: 'runtime_failed',
                provider: 'cpa',
                model: 'gemini-4-neon-xhigh',
                httpStatus: 400,
                retryable: false,
                raw: '',
            }),
            '该渠道不支持当前地区',
            reason,
        );
    }
});

/**
 * 真机样本：运行侧把上下文溢出的原始失败说明连同 Rust Debug 外壳写进了正文，
 * 界面只剩一大段转义 JSON，既没有结论也没有读数。
 */
const TRANSPORT_DEBUG =
    '本轮执行未完成： 全部 1 个渠道均失败，最后错误： Provider(Transport { message: "provider_code=context_window_exceeded; {\\"error\\": {\\"code\\":400,\\"message\\":\\"The input token count exceeds the maximum number of tokens allowed (1048576); input token count: 1314469.\\",\\"status\\":\\"INVALID_ARGUMENT\\"}}", http_status: Some(400), provider_event_type: None, upstream_request_id: None });; 上下文超出后未能替换窗口，放弃重试（maxOverflowRetries=1） (runtime_failed)';

test('Rust Debug 外壳的传输错误解成失败卡事实，并给中文读数结论', () => {
    const report = parseFailureReport(TRANSPORT_DEBUG);
    assert.ok(report !== null);
    assert.equal(report.code, 'context_window_exceeded');
    assert.equal(report.category, 'provider_transport');
    assert.equal(report.httpStatus, 400);
    assert.equal(report.retryable, false, '窗口溢出不是换个渠道就能好的失败');
    assert.equal(failureHeadline(report), '上下文超出窗口');
    assert.equal(failureReason(report), '输入 1,314,469 tokens，超过窗口上限 1,048,576 tokens。');
    assert.equal(report.raw, TRANSPORT_DEBUG, '原始回执整段保留给展开查看');
});

test('去掉 Debug 外壳的 provider_code 原文同样解出事实', () => {
    const report = parseFailureReport(
        '本轮执行未完成：provider_code=context_window_exceeded; {"error":{"code":400,"message":"The input token count exceeds the maximum number of tokens allowed (1048576); input token count: 1314469.","status":"INVALID_ARGUMENT"}}；上下文超出后未能替换窗口，放弃重试（maxOverflowRetries=1）',
    );
    assert.ok(report !== null);
    assert.equal(report.code, 'context_window_exceeded');
    assert.equal(report.httpStatus, 400);
    assert.equal(failureReason(report), '输入 1,314,469 tokens，超过窗口上限 1,048,576 tokens。');
});

test('结构化失败缺错误码时由正文读数补齐，供应商与尝试次数不丢', () => {
    const base = failureReportFromPayload({
        provider: 'cpa',
        model: 'gemini-4-neon-xhigh',
        failure: {
            category: 'runtime',
            code: 'runtime_failed',
            redactedMessage: '全部 1 个渠道均失败，最后错误： Provider(Transport { … })；上下文超出后未能替换窗口，放弃重试',
            attemptCount: 1,
        },
    });
    assert.ok(base !== null);
    const merged = enrichFailureReport(base, parseFailureReport(TRANSPORT_DEBUG));
    assert.equal(merged.code, 'context_window_exceeded');
    assert.equal(merged.category, 'provider_transport');
    assert.equal(merged.httpStatus, 400);
    assert.equal(merged.reason, '输入 1,314,469 tokens，超过窗口上限 1,048,576 tokens。');
    assert.equal(merged.provider, 'cpa');
    assert.equal(merged.model, 'gemini-4-neon-xhigh');
    assert.equal(merged.attemptCount, 1);
    assert.equal(merged.raw, TRANSPORT_DEBUG);
});
