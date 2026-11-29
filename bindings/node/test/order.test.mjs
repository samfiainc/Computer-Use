// Actions run in the order they were issued, one at a time, whether or not they are awaited.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { Computer } from 'computer-use-native';

test('un-awaited actions keep their order and never interleave', async () => {
  const computer = Computer.mock();
  const n = 400;
  const pending = [];
  for (let i = 0; i < n; i++) {
    switch (i % 4) {
      case 0:
        pending.push(computer.type(`t${i}`));
        break;
      case 1:
        pending.push(computer.click(i, i));
        break;
      case 2:
        pending.push(computer.key('cmd+a'));
        break;
      default:
        pending.push(computer.drag({ x: i, y: 0 }, { x: i, y: 9 }));
    }
  }
  await Promise.all(pending);
  const events = computer.mock.takeEvents();
  let at = 0;
  for (let i = 0; i < n; i++) {
    switch (i % 4) {
      case 0:
        assert.deepEqual(events[at++], { type: 'type_text', text: `t${i}` });
        break;
      case 1:
        assert.deepEqual(
          events.slice(at, (at += 3)).map((e) => [e.type, e.x, e.y]),
          [
            ['mouse_move', i, i],
            ['mouse_down', i, i],
            ['mouse_up', i, i],
          ],
        );
        break;
      case 2:
        assert.deepEqual(
          events.slice(at, (at += 2)).map((e) => [e.type, e.key]),
          [
            ['key_down', 'a'],
            ['key_up', 'a'],
          ],
        );
        break;
      default:
        assert.deepEqual(
          events.slice(at, (at += 4)).map((e) => [e.type, e.x, e.y]),
          [
            ['mouse_move', i, 0],
            ['mouse_down', i, 0],
            ['mouse_drag', i, 9],
            ['mouse_up', i, 9],
          ],
        );
    }
  }
  assert.equal(at, events.length);
});

test('every kind of action shares the one queue, across the objects that issue them', async () => {
  const computer = Computer.mock();
  const observation = await computer.observe({ ocr: 'off' });
  const button = await computer.findOne('button');
  const field = await computer.findOne('textfield');
  const all = [
    computer.perform({ type: 'wait', ms: 40 }),
    computer.move(1, 1),
    button.press(),
    field.setValue('a'),
    field.focus(),
    computer.scroll(0, 5),
    observation.click(observation.marks.find((m) => m.role === 'button').index),
    computer.keyDown('shift'),
    computer.mouseDown({ at: { x: 2, y: 2 } }),
    computer.mouseUp({ at: { x: 2, y: 2 } }),
    computer.keyUp('shift'),
    computer.launch('MockApp'),
    computer.activate(4242),
    computer.focusWindow(1),
    computer.open('mock://x'),
    button.click(),
    computer.clickMark(observation.marks[0].index),
  ];
  await Promise.all(all);
  assert.deepEqual(
    computer.mock.events().map((e) => e.type),
    [
      'mouse_move', // move
      'element_action', // button.press
      'set_value',
      'focus',
      'scroll',
      'element_action', // observation.click on the button mark
      'key_down',
      'mouse_move', // mouseDown at a point
      'mouse_down',
      'mouse_drag', // mouseUp at a point
      'mouse_up',
      'key_up',
      'launch',
      'activate',
      'focus_window',
      'open',
      'mouse_move', // button.click
      'mouse_down',
      'mouse_up',
      'mouse_move', // clickMark on the text field mark
      'mouse_down',
      'mouse_up',
    ],
  );
});

test('a failed action does not stall or reorder the ones behind it', async () => {
  const computer = Computer.mock();
  const results = await Promise.allSettled([
    computer.type('a'),
    computer.press('gone'),
    computer.key('hyper+q'),
    computer.type('b'),
    computer.quit(1),
    computer.type('c'),
  ]);
  assert.deepEqual(
    results.map((r) => r.status),
    ['fulfilled', 'rejected', 'rejected', 'fulfilled', 'rejected', 'fulfilled'],
  );
  assert.deepEqual(
    computer.mock.events().map((e) => e.text),
    ['a', 'b', 'c'],
  );
});

test('arguments are captured when the call is made, not when its turn comes', async () => {
  const computer = Computer.mock();
  const point = { x: 1, y: 2 };
  const action = { type: 'type_text', text: 'original' };
  const path = [
    { x: 0, y: 0 },
    { x: 5, y: 5 },
  ];
  const chord = ['cmd', 'a'];
  const all = [
    computer.perform({ type: 'wait', ms: 30 }),
    computer.click(point),
    computer.perform(action),
    computer.drag(path),
    computer.key(chord),
    computer.scroll(0, 1, point),
    computer.move(point),
  ];
  point.x = 99;
  action.text = 'mutated';
  path[1].x = 99;
  chord[1] = 'q';
  await Promise.all(all);
  const events = computer.mock.events();
  assert.ok(!events.some((e) => e.x === 99 || e.text === 'mutated' || e.key === 'q'), JSON.stringify(events));
  assert.equal(events.find((e) => e.type === 'type_text').text, 'original');
});

test('reads are not held up by queued actions', async () => {
  const computer = Computer.mock();
  const started = performance.now();
  const slow = computer.perform({ type: 'wait', ms: 200 });
  const typed = computer.type('queued');
  await computer.displays();
  await computer.tree();
  assert.equal((await computer.cursorPosition()).x, 640);
  assert.ok(performance.now() - started < 150, 'reads did not wait for the action queue');
  assert.deepEqual(computer.mock.events(), [], 'the queued action has not run yet');
  await Promise.all([slow, typed]);
  assert.ok(performance.now() - started >= 190);
});
