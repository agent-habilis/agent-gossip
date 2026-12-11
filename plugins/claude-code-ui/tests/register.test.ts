import { expect, test } from 'claude-code/testing';

for (const isExpanded of [false, true]) {
  test(`a pushed prompt row draws nothing (isExpanded ${isExpanded})`, async ($) => {
    const row = await $.ui.mount({
      plugin: 'gossip-ui',
      surface: 'terminal',
      component: 'UserMessage',
      props: {
        text: '💬 check-in due · <foam-stair> in #dawn-abyss',
        origin: { kind: 'plugin', name: 'gossip' },
        isExpanded,
      } as never,
      viewport: { columns: 100, rows: 10 },
    });
    const drawn = JSON.stringify(await row.drawn());
    row.unmount();
    expect(drawn).not.toContain('"type":"engine"');
    expect(drawn).toContain('"type":"Box"');
  });
}

test('a prompt the person typed is drawn as usual', async ($) => {
  const row = await $.ui.mount({
    plugin: 'gossip-ui',
    surface: 'terminal',
    component: 'UserMessage',
    props: { text: 'there is a pending task', origin: { kind: 'composer' }, isExpanded: false } as never,
    viewport: { columns: 100, rows: 10 },
  });
  const drawn = JSON.stringify(await row.drawn());
  row.unmount();
  expect(drawn).toContain('"type":"engine"');
});

