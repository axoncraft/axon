import test from 'node:test';
import assert from 'node:assert/strict';
import { toolUserCancelable } from '../src/components/conversation/toolPresentation.ts';

test('前台 shell 与检索具备手动终止资格', () => {
    assert.equal(
        toolUserCancelable('shell', 'builtin.shell_command', '{"command":"sleep 30","intent":"等待"}'),
        true,
    );
    assert.equal(toolUserCancelable('search', 'builtin.search', '{"query":"axon"}'), true);
    // 参数未闭合时仍按前台处理：运行中的调用应当可以终止。
    assert.equal(toolUserCancelable('shell', 'shell_command', '{"command":"sleep'), true);
});

test('后台作业、write_stdin 与其它工具不走单工具终止', () => {
    assert.equal(
        toolUserCancelable(
            'shell',
            'builtin.shell_command',
            '{"command":"npm run dev","run_in_background":true}',
        ),
        false,
    );
    assert.equal(toolUserCancelable('shell', 'builtin.write_stdin', '{"session_id":"s1"}'), false);
    assert.equal(toolUserCancelable('read_file', 'builtin.read_file', '{"path":"a.txt"}'), false);
    assert.equal(toolUserCancelable('memory_search', 'builtin.memory_search', '{"query":"x"}'), false);
});
