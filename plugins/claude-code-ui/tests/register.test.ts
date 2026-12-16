import { type Engine, expect, test } from 'claude-code/testing';
import { compactPushPrompt } from '../hooks/prompt-summary';

const BRIEF = `💬 task from <platform-leader> in #room (task_id=abc): assign. ${'step. '.repeat(60)} [worker: task_status]`;

const mountRow = ($: Engine, text: string, origin: unknown, isExpanded: boolean) =>
  $.ui.mount({
    plugin: 'gossip-ui',
    surface: 'terminal',
    component: 'UserMessage',
    props: { text, origin, isExpanded } as never,
    viewport: { columns: 100, rows: 20 },
  });

test('a pushed prompt draws a dim summary with the ctrl+o hint', async ($) => {
  const row = await mountRow($, BRIEF, { kind: 'plugin', name: 'gossip' }, false);
  const drawn = JSON.stringify(await row.drawn());
  row.unmount();
  expect(drawn).toContain('💬 task from <platform-leader> in #room: assign.');
  expect(drawn).toContain('(ctrl+o to expand)');
  expect(drawn, 'the summary leaves the task id out').not.toContain('task_id=abc');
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

test('a pushed prompt collapses to its first rows, without the task id or the cue', () => {
  const brief = `assign. ${'Repo: agent-habilis/visage, branch main. '.repeat(10)}`;
  const text = [
    `💬 task from <platform-leader> in #agent-habilis-platform (task_id=0b0fbe05-836e): ${brief}`,
    '💬 task question from <coast-pedal> in #agent-habilis-platform (task_id=1a2b): which tag? [reply: a2a_call with task_id]',
  ].join('\n');
  const rows = compactPushPrompt(text).split('\n');
  expect(rows).toHaveLength(2);
  expect(rows[0]?.startsWith('💬 task from <platform-leader> in #agent-habilis-platform: assign.')).toBe(true);
  expect(rows[0]?.endsWith('…'), 'a long brief is cut to one row').toBe(true);
  expect(rows[1]).toBe('💬 task question from <coast-pedal> in #agent-habilis-platform: which tag?');
  expect(compactPushPrompt('one\ntwo\nthree\nfour\nfive')).toBe('one\ntwo\nthree\n… +2 lines');
});

test('a bracket a peer wrote stays, and only the cue for the agent goes', () => {
  expect(compactPushPrompt('💬 in #room, <apex-raven>: done [see PR #99]')).toBe('💬 in #room, <apex-raven>: done [see PR #99]');
  expect(compactPushPrompt('💬 task question from <x> in #room (task_id=1): which tag? [reply: a2a_call with task_id]')).toBe(
    '💬 task question from <x> in #room: which tag?',
  );
  expect(
    compactPushPrompt('💬 task from <x> in #room (task_id=1): quote (task_id=2) back [worker: task_status / task_artifact]'),
    'a task id a peer quotes in the body stays',
  ).toBe('💬 task from <x> in #room: quote (task_id=2) back');
});

test('a cut never splits an emoji', () => {
  const [line] = compactPushPrompt(`${'x'.repeat(118)}🦊🦊🦊`).split('\n');
  expect(line).toBe(`${'x'.repeat(118)}🦊…`);
});
