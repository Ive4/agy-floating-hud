import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  VALID_COLLAPSED_STYLES,
  applySettingsPatch,
  bridgeStatusCacheKey,
  createBridgeStatusWriter,
  createDemandIntervalController,
  defaultCollapsedStyleForPlatform,
  isPidAlive,
  normalizeSettings,
  resolveAppDataDir,
  resolveHelperLaunchSpec,
  resolvePluginDataDir,
  stopProcessByPid,
} from './platform_utils.mjs';

const __dirname = dirname(fileURLToPath(import.meta.url));
const PLUGIN_ROOT = resolve(__dirname, '..', '..');

describe('resolveHelperLaunchSpec', () => {
  it('resolves Windows bin\\agy-floating-hud.exe with detached & windowsHide', () => {
    const expected = 'C:\\Users\\dev\\.gemini\\config\\plugins\\agy-floating-hud\\bin\\agy-floating-hud.exe';
    const spec = resolveHelperLaunchSpec(
      'C:\\Users\\dev\\.gemini\\config\\plugins\\agy-floating-hud',
      'win32',
      (p) => p === expected,
    );
    assert.ok(spec);
    assert.equal(spec.kind, 'binary');
    assert.equal(spec.command, expected);
    assert.deepEqual(spec.args, []);
    assert.deepEqual(spec.options, { detached: true, stdio: 'ignore', windowsHide: true });
  });

  it('returns null on Windows when binary is missing', () => {
    const spec = resolveHelperLaunchSpec('C:\\plugin', 'win32', () => false);
    assert.equal(spec, null);
  });

  it('prefers macos/AgyFloatingHud.app via /usr/bin/open -g -a on darwin', () => {
    const appPath = '/opt/plugin/macos/AgyFloatingHud.app';
    const appBin = `${appPath}/Contents/MacOS/AgyFloatingHud`;
    const fallbackBin = '/opt/plugin/bin/agy-floating-hud';
    const spec = resolveHelperLaunchSpec('/opt/plugin', 'darwin', (p) => p === appBin || p === fallbackBin);
    assert.ok(spec);
    assert.equal(spec.kind, 'macos-app');
    assert.equal(spec.command, '/usr/bin/open');
    assert.deepEqual(spec.args, ['-g', '-a', appPath]);
    assert.deepEqual(spec.options, { detached: true, stdio: 'ignore' });
  });

  it('falls back to bin/agy-floating-hud on darwin when .app bundle is absent', () => {
    const fallbackBin = '/opt/plugin/bin/agy-floating-hud';
    const spec = resolveHelperLaunchSpec('/opt/plugin', 'darwin', (p) => p === fallbackBin);
    assert.ok(spec);
    assert.equal(spec.kind, 'binary');
    assert.equal(spec.command, fallbackBin);
    assert.deepEqual(spec.args, []);
    assert.deepEqual(spec.options, { detached: true, stdio: 'ignore' });
  });

  it('resolves bin/agy-floating-hud detached on linux', () => {
    const linuxBin = '/home/user/.gemini/config/plugins/agy-floating-hud/bin/agy-floating-hud';
    const spec = resolveHelperLaunchSpec(
      '/home/user/.gemini/config/plugins/agy-floating-hud',
      'linux',
      (p) => p === linuxBin,
    );
    assert.ok(spec);
    assert.equal(spec.kind, 'binary');
    assert.equal(spec.command, linuxBin);
    assert.deepEqual(spec.args, []);
    assert.deepEqual(spec.options, { detached: true, stdio: 'ignore' });
  });
});

describe('isPidAlive & stopProcessByPid', () => {
  it('validates PIDs and handles EPERM vs ESRCH', () => {
    assert.equal(isPidAlive(0), false);
    assert.equal(isPidAlive(1), false);
    assert.equal(isPidAlive(-5), false);
    assert.equal(isPidAlive(NaN), false);
    assert.equal(isPidAlive(4242, () => {}), true);
    assert.equal(
      isPidAlive(4242, () => {
        const err = new Error('permission denied');
        err.code = 'EPERM';
        throw err;
      }),
      true,
    );
    assert.equal(
      isPidAlive(4242, () => {
        const err = new Error('not found');
        err.code = 'ESRCH';
        throw err;
      }),
      false,
    );
  });

  it('stops process on win32 with process.kill(pid) first without taskkill when exited', () => {
    let alive = true;
    const killCalls = [];
    const spawnCalls = [];
    const res = stopProcessByPid(8888, {
      platform: 'win32',
      killFn: (pid, sig) => {
        killCalls.push([pid, sig]);
        if (sig === 0) {
          if (!alive) {
            const e = new Error('ESRCH');
            e.code = 'ESRCH';
            throw e;
          }
          return;
        }
        alive = false;
      },
      spawnSyncFn: (...args) => {
        spawnCalls.push(args);
        return { status: 0 };
      },
    });
    assert.deepEqual(res, { attempted: true, killed: true, usedFallback: false });
    assert.equal(killCalls[0][0], 8888);
    assert.equal(killCalls[0][1], undefined);
    assert.equal(spawnCalls.length, 0);
  });

  it('falls back to taskkill /PID <pid> /T /F on win32 when process.kill fails or process stays alive', () => {
    let alive = true;
    const spawnCalls = [];
    const res = stopProcessByPid(9999, {
      platform: 'win32',
      killFn: (_pid, sig) => {
        if (sig === 0) {
          if (!alive) {
            const e = new Error('ESRCH');
            e.code = 'ESRCH';
            throw e;
          }
          return;
        }
        const err = new Error('access denied');
        err.code = 'EPERM';
        throw err;
      },
      spawnSyncFn: (cmd, args, opts) => {
        spawnCalls.push({ cmd, args, opts });
        alive = false;
        return { status: 0 };
      },
    });
    assert.deepEqual(res, { attempted: true, killed: true, usedFallback: true });
    assert.equal(spawnCalls.length, 1);
    assert.equal(spawnCalls[0].cmd, 'taskkill');
    assert.deepEqual(spawnCalls[0].args, ['/PID', '9999', '/T', '/F']);
    assert.equal(spawnCalls[0].opts.windowsHide, true);
  });

  it('uses SIGTERM on darwin and linux without calling taskkill', () => {
    const calls = [];
    for (const platform of ['darwin', 'linux']) {
      const res = stopProcessByPid(5555, {
        platform,
        killFn: (pid, sig) => calls.push([platform, pid, sig]),
        spawnSyncFn: () => {
          throw new Error('taskkill must not be called on POSIX');
        },
      });
      assert.deepEqual(res, { attempted: true, killed: true, usedFallback: false });
    }
    assert.deepEqual(calls, [
      ['darwin', 5555, 'SIGTERM'],
      ['linux', 5555, 'SIGTERM'],
    ]);
  });
});

describe('platform-aware settings & data paths', () => {
  it('defaults collapsedStyle to e05 on darwin and island on win32/linux when omitted', () => {
    assert.equal(defaultCollapsedStyleForPlatform('darwin'), 'e05');
    assert.equal(defaultCollapsedStyleForPlatform('win32'), 'island');
    assert.equal(defaultCollapsedStyleForPlatform('linux'), 'island');

    assert.equal(normalizeSettings({}, 'darwin').collapsedStyle, 'e05');
    assert.equal(normalizeSettings({}, 'win32').collapsedStyle, 'island');
    assert.equal(normalizeSettings({}, 'linux').collapsedStyle, 'island');
  });

  it('accepts all 12 collapsed styles on every platform and migrates pine -> bamboo', () => {
    assert.equal(VALID_COLLAPSED_STYLES.length, 12);
    for (const platform of ['darwin', 'win32', 'linux']) {
      for (const style of VALID_COLLAPSED_STYLES) {
        const s = normalizeSettings({ collapsedStyle: style, theme: 'pine' }, platform);
        assert.equal(s.collapsedStyle, style);
        assert.equal(s.theme, 'bamboo');
      }
    }
  });

  it('clamps numeric bounds and clears custom anchors / dismissedSessions appropriately', () => {
    const initial = normalizeSettings(
      {
        positionPreset: 'custom',
        customAnchorX: 120,
        customTopY: 40,
        dismissedSessions: { abc: 123 },
      },
      'win32',
    );
    const updated = applySettingsPatch(
      initial,
      {
        opacity: 0.05,
        hoverDelay: 9.9,
        maxSessionsShown: 42,
        positionPreset: 'top_right',
        clearedCompletedBefore: 1700000000,
      },
      'win32',
    );
    assert.equal(updated.opacity, 0.2);
    assert.equal(updated.hoverDelay, 1.2);
    assert.equal(updated.maxSessionsShown, 8);
    assert.equal(updated.positionPreset, 'top_right');
    assert.equal('customAnchorX' in updated, false);
    assert.equal('customTopY' in updated, false);
    assert.equal('dismissedSessions' in updated, false);
    assert.equal(updated.clearedCompletedBefore, 1700000000);
  });

  it('resolves Antigravity app & plugin data directories across platforms', () => {
    assert.equal(
      resolveAppDataDir({ AGY_DESKTOP_DATA_DIR: '/custom/agy' }, '/home/u', 'linux'),
      '/custom/agy',
    );
    assert.equal(
      resolveAppDataDir(
        { ANTIGRAVITY_EXECUTABLE_DATA_DIR: 'C:\\Users\\u\\.gemini\\antigravity\\sidecar_data\\agy-floating-hud\\floating_hud' },
        'C:\\Users\\u',
        'win32',
      ),
      'C:\\Users\\u\\.gemini\\antigravity',
    );
    assert.equal(
      resolvePluginDataDir({}, 'C:\\Users\\u', 'win32'),
      'C:\\Users\\u\\.gemini\\antigravity\\plugin_data\\agy-floating-hud',
    );
    assert.equal(
      resolvePluginDataDir({ PLUGIN_DATA: '/tmp/plugin-data' }, '/home/u', 'linux'),
      '/tmp/plugin-data',
    );
  });
});

describe('resource optimization controllers', () => {
  it('writes bridge_status.json only on first boot or actual state change (ignoring updatedAt)', () => {
    const writes = [];
    let tick = 0;
    const writer = createBridgeStatusWriter({
      writeFn: (payload) => writes.push(payload),
      nowIsoFn: () => `2026-12-26T00:00:0${tick++}Z`,
    });

    const base = {
      connected: false,
      pid: 1234,
      wsClients: 0,
      waiters: 0,
      fastPort: 54321,
      lastAckedSeq: 0,
      lastJumpLatencyMs: null,
    };

    assert.equal(writer.writeIfChanged(base), true);
    assert.equal(writer.writeIfChanged({ ...base }), false);
    assert.equal(writes.length, 1);

    // Changing any real field triggers exactly one write
    assert.equal(writer.writeIfChanged({ ...base, connected: true, wsClients: 1 }), true);
    assert.equal(writer.writeIfChanged({ ...base, connected: true, wsClients: 1 }), false);
    assert.equal(writes.length, 2);
    assert.equal(writes[0].updatedAt, '2026-12-26T00:00:00Z');
    assert.equal(writes[1].updatedAt, '2026-12-26T00:00:01Z');
    assert.notEqual(bridgeStatusCacheKey(base), bridgeStatusCacheKey({ ...base, wsClients: 1 }));
  });

  it('only runs demand interval when active listeners > 0 and stops when idle', () => {
    const activeTimers = new Map();
    let nextId = 1;
    let ticks = 0;

    const ctrl = createDemandIntervalController({
      onTick: () => {
        ticks += 1;
      },
      intervalMs: 2000,
      setIntervalFn: (fn, ms) => {
        const id = nextId++;
        const handle = { id, ms, fn, unrefCalled: false, unref() { this.unrefCalled = true; } };
        activeTimers.set(id, handle);
        return handle;
      },
      clearIntervalFn: (handle) => {
        activeTimers.delete(handle.id);
      },
    });

    assert.equal(ctrl.isActive(), false);
    assert.equal(activeTimers.size, 0);

    // Staying at 0 keeps timer inactive
    ctrl.sync(0);
    assert.equal(ctrl.isActive(), false);
    assert.equal(activeTimers.size, 0);

    // First client starts one 2000ms timer
    ctrl.sync(1);
    assert.equal(ctrl.isActive(), true);
    assert.equal(activeTimers.size, 1);
    const [timer] = activeTimers.values();
    assert.equal(timer.ms, 2000);
    assert.equal(timer.unrefCalled, true);

    // Second client does not create duplicate timers
    ctrl.sync(2);
    assert.equal(activeTimers.size, 1);
    timer.fn();
    assert.equal(ticks, 1);

    // Returning to 0 stops the timer completely
    ctrl.sync(0);
    assert.equal(ctrl.isActive(), false);
    assert.equal(activeTimers.size, 0);
  });
});

describe('main.mjs & hooks.json contracts', () => {
  it('preserves all HTTP/WS routes and eliminates unconditional 250ms and 5000ms intervals', () => {
    const src = readFileSync(join(__dirname, 'main.mjs'), 'utf8');

    for (const route of [
      "app.page('/',",
      "app.page('/bridge',",
      "'/api/state'",
      "'/api/wait-nav'",
      "'/api/ack-nav'",
      "'/api/settings'",
      "'/api/helper'",
      "'/api/clear-completed'",
      "'/api/dismiss-session'",
      "req.url === '/jump'",
      "req.url === '/status'",
      "fastServer.on('upgrade'",
    ]) {
      assert.ok(src.includes(route), `main.mjs must preserve route/handler: ${route}`);
    }

    assert.equal(
      /setInterval\s*\(\s*checkNavFileAndWake\s*,\s*250\s*\)/.test(src),
      false,
      'main.mjs must not have unconditional 250ms nav polling interval',
    );
    assert.equal(
      /setInterval\s*\(\s*writeBridgeStatus\s*,\s*5000\s*\)/.test(src),
      false,
      'main.mjs must not have unconditional 5000ms bridge_status write interval',
    );
  });

  it('configures all 5 hooks in hooks.json to invoke native ./bin/agy-floating-hud hook', () => {
    const hooks = JSON.parse(readFileSync(join(PLUGIN_ROOT, 'hooks.json'), 'utf8'));
    const tracker = hooks['agy-floating-hud-tracker'];
    assert.ok(tracker, 'agy-floating-hud-tracker must exist');
    assert.equal(tracker.SessionStart[0].command, './bin/agy-floating-hud hook');
    assert.equal(tracker.PreInvocation[0].command, './bin/agy-floating-hud hook');
    assert.equal(tracker.PostToolUse[0].hooks[0].command, './bin/agy-floating-hud hook');
    assert.equal(tracker.PostInvocation[0].command, './bin/agy-floating-hud hook');
    assert.equal(tracker.Stop[0].command, './bin/agy-floating-hud hook');
  });
});
