import { type Engine, expect, test } from 'claude-code/testing';
import { compactPushPrompt, expandHint } from '../hooks/prompt-summary';

const BRIEF = `💬 task from <platform-leader> in #room (task_id=abc) [worker: task_status]: assign. ${'step. '.repeat(60)}`;

const mountRow = ($: Engine, text: string, origin: unknown, isExpanded: boolean) =>
  $.ui.mount({
    plugin: 'gossip-ui',
    surface: 'terminal',
    component: 'UserMessage',
    props: { text, origin, isExpanded } as never,
    viewport: { columns: 100, rows: 20 },
  });

test('a pushed prompt draws two dim rows cut at the edge, the second with the ctrl+o hint', async ($) => {
  const row = await mountRow($, `${BRIEF}\nsecond\nthird`, { kind: 'plugin', name: 'gossip' }, false);
  const drawn = JSON.stringify(await row.drawn());
  row.unmount();
  expect(drawn).toContain('💬 task from <platform-leader> in #room: assign.');
  expect(drawn, 'a long first line is cut, not wrapped').toContain('"wrap":"truncate-end"');
  expect(drawn).toContain('… +2 lines (ctrl+o to expand)');
  expect(drawn, 'the summary leaves the task id out').not.toContain('task_id=abc');
  expect(drawn, 'the hidden lines stay hidden').not.toContain('second');
});

test('ctrl+o draws the row as the engine does', async ($) => {
  const row = await mountRow($, BRIEF, { kind: 'plugin', name: 'gossip' }, true);
  expect(JSON.stringify(await row.drawn())).toContain('"type":"engine"');
  row.unmount();
});

test('a prompt the person typed is drawn as usual', async ($) => {
  const row = await mountRow($, 'there is a pending task', { kind: 'composer' }, false);
  expect(JSON.stringify(await row.drawn())).toContain('"type":"engine"');
  row.unmount();
});

test('a pushed prompt collapses to its first line and the count of the others', () => {
  const text = [
    '💬 task from <platform-leader> in #agent-habilis-platform (task_id=0b0fbe05-836e): assign.   brief',
    '',
    '💬 task question from <coast-pedal> in #agent-habilis-platform (task_id=1a2b) [reply: a2a_call with task_id]: which tag?',
  ].join('\n');
  const summary = compactPushPrompt(text);
  expect(summary).toEqual({ first: '💬 task from <platform-leader> in #agent-habilis-platform: assign. brief', hidden: 1 });
  expect(expandHint(summary, '(x)')).toBe('… +1 line (x)');
  expect(expandHint(compactPushPrompt('one\ntwo\nthree'), '(x)')).toBe('… +2 lines (x)');
  expect(expandHint(compactPushPrompt('one'), '(x)'), 'nothing hidden, only the hint').toBe('(x)');
});

test('a bracket a peer wrote stays, and only the cue for the agent goes', () => {
  const first = (text: string) => compactPushPrompt(text).first;
  expect(first('💬 in #room, <apex-raven>: done [see PR #99]')).toBe('💬 in #room, <apex-raven>: done [see PR #99]');
  expect(first('💬 task question from <x> in #room (task_id=1) [reply: a2a_call with task_id]: which tag? [reply: with send_msg]')).toBe(
    '💬 task question from <x> in #room: which tag? [reply: with send_msg]',
  );
  expect(
    first('💬 task from <x> in #room (task_id=1) [worker: task_status / task_artifact]: quote (task_id=2) back'),
    'a task id a peer quotes in the body stays',
  ).toBe('💬 task from <x> in #room: quote (task_id=2) back');
});
