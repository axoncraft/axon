import test from 'node:test';
import assert from 'node:assert/strict';

import {
    conversationSubscriptionKey,
    createSubscriptionOrder,
} from '../src/conversation/subscriptionOrder.ts';

/*
 * 订阅时序门与订阅目标键：
 *
 * 1) 退订与订阅是两个异步命令，落在同一个 subscribeId 上时，先发出的退订可能后执行、
 *    把刚建立的订阅删掉；通知没有回放路径，这条会话就静默失聪。门的作用是让订阅先等
 *    在途退订落地，且失败与超时都不阻塞。
 * 2) 同一订阅目标只因依赖身份变化而重跑时，不该拆订阅重建；目标键相同即为此判据。
 */

/** 让出一个宏任务：模拟「异步命令还没落地」。 */
function nextTask() {
    return new Promise((resolve) => setTimeout(resolve, 0));
}

test('订阅会等待同一标识的在途退订落地', async () => {
    const order = createSubscriptionOrder();
    const subscribeId = 'session-notifications:01MSAMPLE';
    let releaseSettled = false;
    order.trackRelease(
        subscribeId,
        (async () => {
            await nextTask();
            releaseSettled = true;
        })(),
    );

    let subscribed = false;
    const subscribe = order.afterPendingRelease(subscribeId).then(() => {
        subscribed = true;
    });

    await Promise.resolve();
    assert.equal(subscribed, false, '退订未落地前不得订阅');
    await subscribe;
    assert.equal(releaseSettled, true, '订阅必须在退订落地之后才发出');
    assert.equal(order.pendingReleaseCount(), 0, '落地后不得残留登记');
});

test('退订失败也放行订阅，不把订阅永久挂住', async () => {
    const order = createSubscriptionOrder();
    const subscribeId = 'session-turns:01MSAMPLE';
    order.trackRelease(subscribeId, Promise.reject(new Error('退订通道不可用')));

    await order.afterPendingRelease(subscribeId);
    assert.equal(order.pendingReleaseCount(), 0, '失败同样要清登记');
});

test('退订迟迟不落地时按上限放行订阅', async () => {
    const order = createSubscriptionOrder(20);
    order.trackRelease('interaction:01MSAMPLE', new Promise(() => undefined));

    const started = Date.now();
    await order.afterPendingRelease('interaction:01MSAMPLE');
    const elapsed = Date.now() - started;

    assert.ok(elapsed >= 15, `应真的等到上限才放行，实际 ${elapsed}ms`);
    assert.ok(elapsed < 1000, `不得无限等待，实际 ${elapsed}ms`);
});

test('没有在途退订时订阅不付任何等待', async () => {
    const order = createSubscriptionOrder();
    const started = Date.now();
    await order.afterPendingRelease('interaction:01MNONE');
    assert.ok(Date.now() - started < 10, '热路径不应等待');
});

test('订阅目标键只在目标真变了的时候才变', () => {
    const target = {
        workspaceId: 'ws-1',
        interactionId: 'session-a',
        destination: 'desktop',
    };
    const sameTargetOtherObject = { ...target };

    assert.equal(
        conversationSubscriptionKey('ws-1', target),
        conversationSubscriptionKey('ws-1', sameTargetOtherObject),
        '目标没变时键必须相同（同会话重跑不拆订阅）',
    );
    assert.notEqual(
        conversationSubscriptionKey('ws-1', target),
        conversationSubscriptionKey('ws-1', { ...target, interactionId: 'session-b' }),
        '换会话必须换键',
    );
    assert.notEqual(
        conversationSubscriptionKey('ws-1', target),
        conversationSubscriptionKey('ws-2', { ...target, workspaceId: 'ws-2' }),
        '换工作区必须换键',
    );
});

test('没有可订阅的目标时目标键为空', () => {
    assert.equal(conversationSubscriptionKey(null, null), null);
    assert.equal(conversationSubscriptionKey('ws-1', null), null);
    assert.equal(
        conversationSubscriptionKey('ws-1', {
            workspaceId: 'ws-1',
            interactionId: 'draft-1',
            draft: true,
        }),
        null,
        '本机草稿没有服务端事实，不建立订阅',
    );
    assert.equal(
        conversationSubscriptionKey('ws-1', {
            workspaceId: 'ws-2',
            interactionId: 'session-a',
        }),
        null,
        '目标不属于当前工作区时不建立订阅',
    );
});
