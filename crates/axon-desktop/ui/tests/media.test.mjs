import test from 'node:test';
import assert from 'node:assert/strict';
import { isAbsoluteMediaPath, mediaKindOf } from '../src/components/conversation/media.ts';

test('正文媒体按后缀分流，图片与普通文件不误判', () => {
    for (const path of ['a.mp3', 'a.wav', 'a.m4a', 'a.aac', 'a.ogg', 'a.flac', 'a.opus']) {
        assert.equal(mediaKindOf(path), 'audio', path);
    }
    for (const path of ['a.mp4', 'a.m4v', 'a.webm', 'a.mov', 'a.ogv']) {
        assert.equal(mediaKindOf(path), 'video', path);
    }
    assert.equal(mediaKindOf('a.MP4'), 'video');
    assert.equal(mediaKindOf('a.png'), null);
    assert.equal(mediaKindOf('a.jpg'), null);
    assert.equal(mediaKindOf('notes.txt'), null);
    assert.equal(mediaKindOf('README'), null);
});

test('查询串、锚点与 Windows 路径不影响媒体判定', () => {
    assert.equal(mediaKindOf('a.mp3?download=1'), 'audio');
    assert.equal(mediaKindOf('a.mp4#t=10'), 'video');
    assert.equal(mediaKindOf('C:\\media\\voice.m4a'), 'audio');
    assert.equal(mediaKindOf('/home/me/clip.webm'), 'video');
});

test('只有本机绝对路径才交给自定义协议', () => {
    assert.equal(isAbsoluteMediaPath('C:\\media\\clip.mp4'), true);
    assert.equal(isAbsoluteMediaPath('/home/me/clip.mp4'), true);
    assert.equal(isAbsoluteMediaPath('\\\\server\\share\\clip.mp4'), true);
    assert.equal(isAbsoluteMediaPath('attachments/clip.mp4'), false);
    assert.equal(isAbsoluteMediaPath('https://example.com/clip.mp4'), false);
});
