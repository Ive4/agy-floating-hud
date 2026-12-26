/**
 * Cross-platform helper supervision, settings normalization, and event-driven
 * resource-optimization primitives for the AGY Floating HUD sidecar.
 *
 * Intentionally uses only Node.js built-ins so it can be imported directly by
 * `main.mjs` inside Antigravity's sidecar runtime and by `test_main.mjs` in CI.
 */

import { spawnSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { homedir } from 'node:os';
import { posix as posixPath, win32 as win32Path } from 'node:path';

export const VALID_STYLE_MODES = ['classic', 'aurora', 'frameless'];
export const VALID_THEMES = ['smoked', 'cosmos', 'bamboo', 'sapphire', 'pewter'];
export const VALID_COLLAPSED_STYLES = [
  'e05',
  'island',
  'e01',
  'e02',
  'e03',
  'e04',
  'e06',
  'e07',
  'e08',
  'e09',
  'e10',
  'capsule',
];
export const VALID_HOVER_MORPHS = ['m1', 'm2', 'm3', 'm4'];
export const VALID_POSITION_PRESETS = ['top_right', 'top_center', 'bottom_right', 'bottom_left', 'custom'];

function getPathApi(platform) {
  return platform === 'win32' ? win32Path : posixPath;
}

export function resolveAppDataDir(env = process.env, homeDir = homedir(), platform = process.platform) {
  const pathApi = getPathApi(platform);
  const override = typeof env?.AGY_DESKTOP_DATA_DIR === 'string' ? env.AGY_DESKTOP_DATA_DIR.trim() : '';
  if (override) {
    return override;
  }

  const raw = typeof env?.ANTIGRAVITY_EXECUTABLE_DATA_DIR === 'string' ? env.ANTIGRAVITY_EXECUTABLE_DATA_DIR.trim() : '';
  if (raw) {
    for (let d = raw; d !== pathApi.dirname(d); d = pathApi.dirname(d)) {
      if (pathApi.basename(d) === 'sidecar_data') {
        return pathApi.dirname(d);
      }
    }
  }
  return pathApi.join(homeDir, '.gemini', 'antigravity');
}

export function resolvePluginDataDir(env = process.env, homeDir = homedir(), platform = process.platform) {
  const pathApi = getPathApi(platform);
  const explicit = typeof env?.PLUGIN_DATA === 'string' ? env.PLUGIN_DATA.trim() : '';
  if (explicit) {
    return explicit;
  }
  return pathApi.join(resolveAppDataDir(env, homeDir, platform), 'plugin_data', 'agy-floating-hud');
}

export function defaultCollapsedStyleForPlatform(platform = process.platform) {
  return platform === 'darwin' ? 'e05' : 'island';
}

export function getDefaultSettings(platform = process.platform) {
  return {
    visible: true,
    pinnedExpanded: false,
    soundEnabled: true,
    autoDimIdle: true,
    opacity: 0.94,
    positionPreset: 'top_right',
    maxSessionsShown: 5,
    styleMode: 'classic',
    theme: 'cosmos',
    collapsedStyle: defaultCollapsedStyleForPlatform(platform),
    hoverMorph: 'm1',
    hoverDelay: 0.18,
  };
}

export function normalizeSettings(saved, platform = process.platform) {
  const defaults = getDefaultSettings(platform);
  const merged = { ...defaults, ...(saved && typeof saved === 'object' ? saved : {}) };

  if (merged.theme === 'pine') {
    merged.theme = 'bamboo';
  }
  if (!VALID_THEMES.includes(merged.theme)) {
    merged.theme = 'cosmos';
  }
  if (!VALID_STYLE_MODES.includes(merged.styleMode)) {
    merged.styleMode = 'classic';
  }
  if (!VALID_COLLAPSED_STYLES.includes(merged.collapsedStyle)) {
    merged.collapsedStyle = defaults.collapsedStyle;
  }
  if (!VALID_HOVER_MORPHS.includes(merged.hoverMorph)) {
    merged.hoverMorph = 'm1';
  }
  if (!VALID_POSITION_PRESETS.includes(merged.positionPreset)) {
    merged.positionPreset = 'top_right';
  }
  if (typeof merged.opacity !== 'number' || !Number.isFinite(merged.opacity)) {
    merged.opacity = 0.94;
  } else {
    merged.opacity = Math.min(1, Math.max(0.2, Number(merged.opacity.toFixed(2))));
  }
  if (typeof merged.maxSessionsShown !== 'number' || !Number.isFinite(merged.maxSessionsShown)) {
    merged.maxSessionsShown = 5;
  } else {
    merged.maxSessionsShown = Math.min(8, Math.max(1, Math.round(merged.maxSessionsShown)));
  }
  if (typeof merged.hoverDelay !== 'number' || !Number.isFinite(merged.hoverDelay)) {
    merged.hoverDelay = 0.18;
  } else {
    merged.hoverDelay = Math.min(1.2, Math.max(0.05, Number(merged.hoverDelay.toFixed(2))));
  }
  return merged;
}

export function applySettingsPatch(current, patch, platform = process.platform) {
  const next = normalizeSettings(current, platform);
  if (!patch || typeof patch !== 'object') {
    return next;
  }

  if (typeof patch.visible === 'boolean') next.visible = patch.visible;
  if (typeof patch.pinnedExpanded === 'boolean') next.pinnedExpanded = patch.pinnedExpanded;
  if (typeof patch.soundEnabled === 'boolean') next.soundEnabled = patch.soundEnabled;
  if (typeof patch.autoDimIdle === 'boolean') next.autoDimIdle = patch.autoDimIdle;
  if (typeof patch.opacity === 'number' && Number.isFinite(patch.opacity)) {
    next.opacity = Math.min(1, Math.max(0.2, Number(patch.opacity.toFixed(2))));
  }
  if (typeof patch.positionPreset === 'string' && VALID_POSITION_PRESETS.includes(patch.positionPreset)) {
    next.positionPreset = patch.positionPreset;
    if (patch.positionPreset !== 'custom') {
      delete next.customTopCenterX;
      delete next.customTopY;
      delete next.customBottomY;
      delete next.customVerticalMode;
      delete next.customAnchorMode;
      delete next.customAnchorX;
    }
  }
  if (typeof patch.maxSessionsShown === 'number' && Number.isFinite(patch.maxSessionsShown)) {
    next.maxSessionsShown = Math.min(8, Math.max(1, Math.round(patch.maxSessionsShown)));
  }
  if (typeof patch.styleMode === 'string' && VALID_STYLE_MODES.includes(patch.styleMode)) {
    next.styleMode = patch.styleMode;
  }
  if (typeof patch.theme === 'string') {
    const mappedTheme = patch.theme === 'pine' ? 'bamboo' : patch.theme;
    if (VALID_THEMES.includes(mappedTheme)) {
      next.theme = mappedTheme;
    }
  }
  if (typeof patch.collapsedStyle === 'string' && VALID_COLLAPSED_STYLES.includes(patch.collapsedStyle)) {
    next.collapsedStyle = patch.collapsedStyle;
  }
  if (typeof patch.hoverMorph === 'string' && VALID_HOVER_MORPHS.includes(patch.hoverMorph)) {
    next.hoverMorph = patch.hoverMorph;
  }
  if (typeof patch.hoverDelay === 'number' && Number.isFinite(patch.hoverDelay)) {
    next.hoverDelay = Math.min(1.2, Math.max(0.05, Number(patch.hoverDelay.toFixed(2))));
  }
  if (typeof patch.clearedCompletedBefore === 'number' && Number.isFinite(patch.clearedCompletedBefore)) {
    next.clearedCompletedBefore = patch.clearedCompletedBefore;
    delete next.dismissedSessions;
  }
  if (patch.dismissedSessions && typeof patch.dismissedSessions === 'object') {
    next.dismissedSessions = patch.dismissedSessions;
  }

  return next;
}

/**
 * Resolves the native Floating HUD executable/bundle and spawn specification
 * for the current platform:
 * - win32:  bin\agy-floating-hud.exe (detached, stdio: 'ignore', windowsHide: true)
 * - darwin: macos/AgyFloatingHud.app via /usr/bin/open -g -a, fallback bin/agy-floating-hud
 * - linux:  bin/agy-floating-hud (detached, stdio: 'ignore')
 */
export function resolveHelperLaunchSpec(pluginRoot, platform = process.platform, pathExists = existsSync) {
  const pathApi = getPathApi(platform);

  if (platform === 'win32') {
    const binPath = pathApi.join(pluginRoot, 'bin', 'agy-floating-hud.exe');
    if (!pathExists(binPath)) return null;
    return {
      kind: 'binary',
      platform: 'win32',
      binaryPath: binPath,
      command: binPath,
      args: [],
      options: {
        detached: true,
        stdio: 'ignore',
        windowsHide: true,
      },
    };
  }

  if (platform === 'darwin') {
    const appPath = pathApi.join(pluginRoot, 'macos', 'AgyFloatingHud.app');
    const appBinPath = pathApi.join(appPath, 'Contents', 'MacOS', 'AgyFloatingHud');
    if (pathExists(appBinPath)) {
      return {
        kind: 'macos-app',
        platform: 'darwin',
        binaryPath: appBinPath,
        appPath,
        command: '/usr/bin/open',
        args: ['-g', '-a', appPath],
        options: {
          detached: true,
          stdio: 'ignore',
        },
      };
    }

    const fallbackBin = pathApi.join(pluginRoot, 'bin', 'agy-floating-hud');
    if (pathExists(fallbackBin)) {
      return {
        kind: 'binary',
        platform: 'darwin',
        binaryPath: fallbackBin,
        command: fallbackBin,
        args: [],
        options: {
          detached: true,
          stdio: 'ignore',
        },
      };
    }

    return null;
  }

  const linuxBin = pathApi.join(pluginRoot, 'bin', 'agy-floating-hud');
  if (!pathExists(linuxBin)) return null;
  return {
    kind: 'binary',
    platform,
    binaryPath: linuxBin,
    command: linuxBin,
    args: [],
    options: {
      detached: true,
      stdio: 'ignore',
    },
  };
}

export function isPidAlive(pid, killFn = process.kill) {
  if (!Number.isInteger(pid) || pid <= 1) return false;
  try {
    killFn(pid, 0);
    return true;
  } catch (err) {
    return err?.code === 'EPERM';
  }
}

export function stopProcessByPid(
  pid,
  {
    platform = process.platform,
    killFn = process.kill,
    spawnSyncFn = spawnSync,
    isAliveFn = isPidAlive,
  } = {},
) {
  if (!Number.isInteger(pid) || pid <= 1) {
    return { attempted: false, killed: false, usedFallback: false };
  }

  if (platform === 'win32') {
    let directFailed = false;
    try {
      killFn(pid);
    } catch (err) {
      if (err?.code === 'ESRCH') {
        return { attempted: true, killed: true, usedFallback: false };
      }
      directFailed = true;
    }

    if (!directFailed && !isAliveFn(pid, killFn)) {
      return { attempted: true, killed: true, usedFallback: false };
    }

    try {
      const res = spawnSyncFn('taskkill', ['/PID', String(pid), '/T', '/F'], {
        stdio: 'ignore',
        windowsHide: true,
        timeout: 3000,
      });
      const killed = res?.status === 0 || !isAliveFn(pid, killFn);
      return { attempted: true, killed, usedFallback: true };
    } catch {
      return { attempted: true, killed: !isAliveFn(pid, killFn), usedFallback: true };
    }
  }

  try {
    killFn(pid, 'SIGTERM');
    return { attempted: true, killed: true, usedFallback: false };
  } catch (err) {
    return { attempted: true, killed: err?.code === 'ESRCH', usedFallback: false };
  }
}

export function bridgeStatusCacheKey(status) {
  return JSON.stringify({
    connected: Boolean(status?.connected),
    pid: Number(status?.pid || 0),
    wsClients: Number(status?.wsClients || 0),
    waiters: Number(status?.waiters || 0),
    fastPort: Number(status?.fastPort || 0),
    lastAckedSeq: Number(status?.lastAckedSeq || 0),
    lastJumpLatencyMs: status?.lastJumpLatencyMs ?? null,
  });
}

export function createBridgeStatusWriter({ writeFn, nowIsoFn = () => new Date().toISOString() }) {
  let lastKey = null;

  return {
    writeIfChanged(status) {
      const key = bridgeStatusCacheKey(status);
      if (key === lastKey) {
        return false;
      }
      writeFn({
        connected: Boolean(status.connected),
        pid: Number(status.pid || 0),
        wsClients: Number(status.wsClients || 0),
        waiters: Number(status.waiters || 0),
        fastPort: Number(status.fastPort || 0),
        lastAckedSeq: Number(status.lastAckedSeq || 0),
        lastJumpLatencyMs: status.lastJumpLatencyMs ?? null,
        updatedAt: nowIsoFn(),
      });
      lastKey = key;
      return true;
    },
    reset() {
      lastKey = null;
    },
    getLastKey() {
      return lastKey;
    },
  };
}

export function createDemandIntervalController({
  onTick,
  intervalMs,
  setIntervalFn = setInterval,
  clearIntervalFn = clearInterval,
}) {
  let timer = null;

  return {
    sync(activeCount) {
      if (activeCount > 0) {
        if (!timer) {
          timer = setIntervalFn(onTick, intervalMs);
          if (timer && typeof timer.unref === 'function') {
            timer.unref();
          }
        }
      } else if (timer) {
        clearIntervalFn(timer);
        timer = null;
      }
      return timer !== null;
    },
    isActive() {
      return timer !== null;
    },
    stop() {
      if (timer) {
        clearIntervalFn(timer);
        timer = null;
      }
    },
  };
}
