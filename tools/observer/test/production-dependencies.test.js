'use strict';

const assert = require('node:assert/strict');
const { test } = require('node:test');
const { packages } = require('../package-lock.json');

test('production installs retain the static server without the build toolchain', () => {
  assert.ok(packages['node_modules/sirv'] && !packages['node_modules/sirv'].dev);
  // A production plugin can pull a development server back in through a peer.
  const buildPackages = Object.entries(packages).filter(([path]) =>
    /(?:^|\/)node_modules\/(?:vite|@tailwindcss\/vite|tailwindcss)$/.test(path),
  );
  assert.ok(buildPackages.length > 0);
  for (const [path, entry] of buildPackages) {
    assert.equal(entry.dev, true, path + ' must be development-only');
  }
});
