// A model's state must reach its view whether or not the app WINDOW has OS
// focus. useModelState subscribed to the core only while useRouteFocused() was
// true, and that is "my route is on top" AND document.hasFocus(): a player
// opened while the window was not focused (measured in the dev shell: the
// core's player model held the stream Ready, the page never received it,
// and loadfile went out the moment the window was brought to the front)
// never loaded. 0.1.54, "it didn't load in the first try".
//
// No DOM test environment or React renderer is installed here, so this pins
// the rule at the source; the dev-shell harness (nav-runs.ps1) is the proof.

const fs = require('fs');
const path = require('path');

const source = fs.readFileSync(path.join(__dirname, '../src/common/useModelState.ts'), 'utf8');
const code = source.replace(/\/\/.*$/gm, '');

test('useModelState gates its core subscription on the route being on top, not on window focus', () => {
    expect(code).not.toMatch(/useRouteFocused\(\)|import useRouteFocused/);
    expect(code).not.toMatch(/hasFocus/);
    expect(code).toMatch(/useRouteOnTop\(\)/);
});
