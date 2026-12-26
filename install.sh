#!/usr/bin/env bash
set -euo pipefail

PLUGIN_NAME="agy-floating-hud"
RELEASE_REPO="${AGY_HUD_RELEASE_REPO:-Ive4/agy-floating-hud}"
RELEASE_TAG="${AGY_HUD_RELEASE_TAG:-}"
TARGET_DIR="${HOME}/.gemini/config/plugins/${PLUGIN_NAME}"
DATA_DIR="${HOME}/.gemini/antigravity/plugin_data/${PLUGIN_NAME}"

usage() {
  cat <<EOF
Usage: ./install.sh [OPTIONS]

Build/download and install AGY Floating HUD for Antigravity Desktop (macOS & Linux).

Options:
  --link         Symlink ${TARGET_DIR} to this directory (default)
  --copy         Copy plugin files into ${TARGET_DIR}
  --rebuild      Force compiling bin/agy-floating-hud locally via cargo build --release
  --source       Skip prebuilt GitHub Release download (use local binary or cargo build)
  --no-launch    Do not auto-start AGY Floating HUD immediately after install
  --uninstall    Stop helper and remove ${TARGET_DIR}
  -h, --help     Show this help message
EOF
}

MODE="link"
REBUILD=0
FROM_SOURCE=0
AUTO_LAUNCH=1
UNINSTALL=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --link)
      MODE="link"
      shift
      ;;
    --copy)
      MODE="copy"
      shift
      ;;
    --rebuild)
      REBUILD=1
      shift
      ;;
    --source)
      FROM_SOURCE=1
      shift
      ;;
    --no-launch)
      AUTO_LAUNCH=0
      shift
      ;;
    --uninstall)
      UNINSTALL=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OS_NAME="$(uname -s)"
ARCH_NAME="$(uname -m)"

extract_json_pid() {
  local file="$1"
  [[ -f "${file}" ]] || return 0
  local pid_line
  pid_line="$(grep -Eo '"pid"[[:space:]]*:[[:space:]]*[0-9]+' "${file}" 2>/dev/null | head -n 1 || true)"
  if [[ -n "${pid_line}" ]]; then
    printf '%s\n' "${pid_line}" | grep -Eo '[0-9]+' | head -n 1 || true
  fi
}

stop_existing_hud() {
  local helper_pid
  helper_pid="$(extract_json_pid "${DATA_DIR}/helper_status.json")"
  if [[ -n "${helper_pid}" && "${helper_pid}" -gt 1 ]]; then
    kill -TERM "${helper_pid}" 2>/dev/null || true
  fi
  pkill -x AgyFloatingHud 2>/dev/null || true
  pkill -x agy-floating-hud 2>/dev/null || true
  if [[ "${OS_NAME}" == "Linux" ]]; then
    pkill -x agy-floating-hu 2>/dev/null || true
  fi
}

stop_existing_sidecar() {
  local fb_pid
  fb_pid="$(extract_json_pid "${DATA_DIR}/fast_bridge.json")"
  if [[ -n "${fb_pid}" && "${fb_pid}" -gt 1 ]]; then
    kill -TERM "${fb_pid}" 2>/dev/null || true
  fi

  local sidecar_log="${HOME}/.gemini/antigravity/sidecar_data/${PLUGIN_NAME}/floating_hud/logs/sidecar.log"
  if [[ -f "${sidecar_log}" ]] && command -v lsof >/dev/null 2>&1; then
    local ports port sidecar_pid
    ports="$(grep -Eo '127\.0\.0\.1:[0-9]+' "${sidecar_log}" 2>/dev/null | tail -n 5 | cut -d: -f2 | sort -u || true)"
    for port in ${ports}; do
      sidecar_pid="$(lsof -ti "tcp:${port}" -sTCP:LISTEN 2>/dev/null | head -n 1 || true)"
      if [[ -n "${sidecar_pid}" ]]; then
        kill -TERM "${sidecar_pid}" 2>/dev/null || true
      fi
    done
  fi
}

if [[ "${UNINSTALL}" == "1" ]]; then
  stop_existing_hud
  rm -rf "${TARGET_DIR}"
  echo "Stopped AGY Floating HUD and removed ${TARGET_DIR}"
  exit 0
fi

resolve_target_triple() {
  case "${OS_NAME}:${ARCH_NAME}" in
    Darwin:arm64|Darwin:aarch64)
      printf '%s\n' "aarch64-apple-darwin"
      ;;
    Darwin:x86_64)
      printf '%s\n' "x86_64-apple-darwin"
      ;;
    Linux:x86_64|Linux:amd64)
      printf '%s\n' "x86_64-unknown-linux-gnu"
      ;;
    *)
      printf '%s\n' ""
      ;;
  esac
}

compute_sha256() {
  local file="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "${file}" | awk '{print tolower($1)}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "${file}" | awk '{print tolower($1)}'
  else
    return 1
  fi
}

fetch_url() {
  local url="$1"
  local dest="$2"
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL --retry 2 --connect-timeout 10 -o "${dest}" "${url}"
  elif command -v wget >/dev/null 2>&1; then
    wget -q -T 15 -O "${dest}" "${url}"
  else
    return 1
  fi
}

is_binary_up_to_date() {
  local bin="$1"
  [[ -x "${bin}" ]] || return 1
  if [[ -f "${SCRIPT_DIR}/Cargo.toml" && -d "${SCRIPT_DIR}/crates" ]]; then
    if [[ "${SCRIPT_DIR}/Cargo.toml" -nt "${bin}" ]]; then
      return 1
    fi
    if [[ -f "${SCRIPT_DIR}/Cargo.lock" && "${SCRIPT_DIR}/Cargo.lock" -nt "${bin}" ]]; then
      return 1
    fi
    local newer
    newer="$(find "${SCRIPT_DIR}/crates" -type f \( -name '*.rs' -o -name 'Cargo.toml' \) -newer "${bin}" 2>/dev/null || true)"
    if [[ -n "${newer}" ]]; then
      return 1
    fi
  fi
  return 0
}

download_release_binary() {
  local target="$1"
  local dest_bin="$2"
  local asset="agy-floating-hud-${target}.tar.gz"
  local base_url
  if [[ -n "${RELEASE_TAG}" ]]; then
    base_url="https://github.com/${RELEASE_REPO}/releases/download/${RELEASE_TAG}"
  else
    base_url="https://github.com/${RELEASE_REPO}/releases/latest/download"
  fi

  local tmp_dir
  tmp_dir="$(mktemp -d)"

  local archive_path="${tmp_dir}/${asset}"
  local sums_path="${tmp_dir}/SHA256SUMS.txt"

  echo "Downloading prebuilt binary ${asset} from ${RELEASE_REPO}..."
  if ! fetch_url "${base_url}/${asset}" "${archive_path}"; then
    rm -rf "${tmp_dir}"
    return 1
  fi
  if ! fetch_url "${base_url}/SHA256SUMS.txt" "${sums_path}"; then
    echo "Warning: failed to download SHA256SUMS.txt; skipping prebuilt binary." >&2
    rm -rf "${tmp_dir}"
    return 1
  fi

  local expected_hash actual_hash
  expected_hash="$(
    tr -d '\r' < "${sums_path}" | awk -v name="${asset}" '
      {
        f = $2
        sub(/^\*/, "", f)
        if (f == name) {
          print tolower($1)
          exit
        }
      }
    '
  )"
  if [[ ! "${expected_hash}" =~ ^[0-9a-f]{64}$ ]]; then
    echo "Warning: SHA256SUMS.txt does not contain a valid checksum for ${asset}." >&2
    rm -rf "${tmp_dir}"
    return 1
  fi

  if ! actual_hash="$(compute_sha256 "${archive_path}")"; then
    echo "Warning: neither sha256sum nor shasum is installed; cannot verify checksum." >&2
    rm -rf "${tmp_dir}"
    return 1
  fi

  if [[ "${actual_hash}" != "${expected_hash}" ]]; then
    echo "Warning: SHA256 mismatch for ${asset} (expected ${expected_hash}, got ${actual_hash})." >&2
    rm -rf "${tmp_dir}"
    return 1
  fi

  local extract_dir="${tmp_dir}/extract"
  mkdir -p "${extract_dir}"
  if ! tar -xzf "${archive_path}" -C "${extract_dir}"; then
    rm -rf "${tmp_dir}"
    return 1
  fi

  local extracted_bin=""
  if [[ -f "${extract_dir}/agy-floating-hud" ]]; then
    extracted_bin="${extract_dir}/agy-floating-hud"
  else
    extracted_bin="$(find "${extract_dir}" -type f -name 'agy-floating-hud' 2>/dev/null | head -n 1 || true)"
  fi

  if [[ -z "${extracted_bin}" || ! -f "${extracted_bin}" ]]; then
    echo "Warning: archive ${asset} did not contain agy-floating-hud binary." >&2
    rm -rf "${tmp_dir}"
    return 1
  fi

  stop_existing_hud
  mkdir -p "$(dirname "${dest_bin}")"
  cp "${extracted_bin}" "${dest_bin}.tmp"
  chmod +x "${dest_bin}.tmp"
  mv -f "${dest_bin}.tmp" "${dest_bin}"
  touch "${dest_bin}"
  rm -rf "${tmp_dir}"
  echo "Verified SHA256 and installed ${dest_bin}"
  return 0
}

build_from_source() {
  local dest_bin="$1"
  if ! command -v cargo >/dev/null 2>&1; then
    echo "Error: cargo is required to build from source (install Rust via https://rustup.rs)." >&2
    exit 1
  fi
  echo "Building AGY Floating HUD from source (cargo build --release)..."
  (cd "${SCRIPT_DIR}" && cargo build --release)
  local built_bin="${SCRIPT_DIR}/target/release/agy-floating-hud"
  if [[ ! -f "${built_bin}" ]]; then
    echo "Error: expected release binary at ${built_bin} was not produced." >&2
    exit 1
  fi
  stop_existing_hud
  mkdir -p "$(dirname "${dest_bin}")"
  cp "${built_bin}" "${dest_bin}.tmp"
  chmod +x "${dest_bin}.tmp"
  mv -f "${dest_bin}.tmp" "${dest_bin}"
  echo "Built ${dest_bin}"
}

build_macos_app_bundle() {
  local src_bin="$1"
  local hud_app="${SCRIPT_DIR}/macos/AgyFloatingHud.app"
  local hud_app_bin="${hud_app}/Contents/MacOS/AgyFloatingHud"
  local hud_plist="${hud_app}/Contents/Info.plist"

  if [[ "${REBUILD}" == "1" || ! -x "${hud_app_bin}" || "${src_bin}" -nt "${hud_app_bin}" || ! -f "${hud_plist}" ]]; then
    echo "Packaging macOS app bundle (${hud_app})..."
    stop_existing_hud
    mkdir -p "${hud_app}/Contents/MacOS"
    cat > "${hud_plist}" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key>
  <string>AgyFloatingHud</string>
  <key>CFBundleIdentifier</key>
  <string>com.biTQm.agy-floating-hud</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>AGY Floating HUD</string>
  <key>CFBundleDisplayName</key>
  <string>AGY Floating HUD</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>2.0.1</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>LSUIElement</key>
  <true/>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
PLIST
    cp "${src_bin}" "${hud_app_bin}.tmp"
    chmod +x "${hud_app_bin}.tmp"
    mv -f "${hud_app_bin}.tmp" "${hud_app_bin}"
    xattr -dr com.apple.quarantine "${hud_app}" "${src_bin}" 2>/dev/null || true
    codesign --force --sign - "${src_bin}" >/dev/null 2>&1 || true
    codesign --force --deep --sign - "${hud_app}" >/dev/null 2>&1 || true
    echo "Packaged & ad-hoc signed ${hud_app}"
  fi
}

chmod +x "${SCRIPT_DIR}/install.sh"

BIN_PATH="${SCRIPT_DIR}/bin/agy-floating-hud"
TARGET_TRIPLE="$(resolve_target_triple)"

if [[ "${REBUILD}" == "0" ]] && is_binary_up_to_date "${BIN_PATH}"; then
  echo "Using up-to-date binary: ${BIN_PATH}"
else
  RESOLVED=0
  if [[ "${REBUILD}" == "0" && "${FROM_SOURCE}" == "0" && -n "${TARGET_TRIPLE}" ]]; then
    if download_release_binary "${TARGET_TRIPLE}" "${BIN_PATH}"; then
      RESOLVED=1
    else
      echo "Prebuilt download unavailable; falling back to local cargo build..."
    fi
  fi
  if [[ "${RESOLVED}" == "0" ]]; then
    build_from_source "${BIN_PATH}"
  fi
fi

if [[ "${OS_NAME}" == "Darwin" ]]; then
  build_macos_app_bundle "${BIN_PATH}"
fi

mkdir -p "${HOME}/.gemini/config/plugins" "${DATA_DIR}"
stop_existing_hud
rm -rf "${TARGET_DIR}"

if [[ "${MODE}" == "copy" ]]; then
  mkdir -p "${TARGET_DIR}"
  if command -v rsync >/dev/null 2>&1; then
    rsync -a \
      --exclude '.git' \
      --exclude '.DS_Store' \
      --exclude '__pycache__' \
      --exclude 'target' \
      "${SCRIPT_DIR}/" "${TARGET_DIR}/"
  else
    (cd "${SCRIPT_DIR}" && tar --exclude='.git' --exclude='.DS_Store' --exclude='__pycache__' --exclude='target' -cf - .) | (cd "${TARGET_DIR}" && tar -xf -)
  fi
  chmod +x "${TARGET_DIR}/install.sh" "${TARGET_DIR}/bin/agy-floating-hud"
  if [[ "${OS_NAME}" == "Darwin" && -d "${TARGET_DIR}/macos/AgyFloatingHud.app" ]]; then
    xattr -dr com.apple.quarantine "${TARGET_DIR}/macos/AgyFloatingHud.app" "${TARGET_DIR}/bin/agy-floating-hud" 2>/dev/null || true
    codesign --force --sign - "${TARGET_DIR}/bin/agy-floating-hud" >/dev/null 2>&1 || true
    codesign --force --deep --sign - "${TARGET_DIR}/macos/AgyFloatingHud.app" >/dev/null 2>&1 || true
  fi
  echo "Copied ${SCRIPT_DIR} -> ${TARGET_DIR}"
else
  ln -s "${SCRIPT_DIR}" "${TARGET_DIR}"
  echo "Linked ${TARGET_DIR} -> ${SCRIPT_DIR}"
fi

if [[ "${AUTO_LAUNCH}" == "1" ]]; then
  stop_existing_sidecar
  stop_existing_hud
  sleep 0.2

  if [[ "${OS_NAME}" == "Darwin" ]]; then
    ACTIVE_APP="${TARGET_DIR}/macos/AgyFloatingHud.app"
    if [[ -d "${ACTIVE_APP}" ]]; then
      open -g -a "${ACTIVE_APP}"
      echo "Launched AGY Floating HUD on desktop (right-click HUD or open Antigravity side panel to configure)."
    elif [[ -x "${TARGET_DIR}/bin/agy-floating-hud" ]]; then
      nohup "${TARGET_DIR}/bin/agy-floating-hud" >/dev/null 2>&1 </dev/null &
      echo "Launched AGY Floating HUD binary on desktop."
    fi
  else
    ACTIVE_BIN="${TARGET_DIR}/bin/agy-floating-hud"
    if [[ -x "${ACTIVE_BIN}" ]]; then
      if [[ -n "${DISPLAY:-}" ]]; then
        nohup "${ACTIVE_BIN}" >/dev/null 2>&1 </dev/null &
        echo "Launched AGY Floating HUD on desktop (use system tray or Antigravity side panel to configure)."
      else
        echo "Installed AGY Floating HUD (${ACTIVE_BIN}); DISPLAY is not set, so desktop launch was skipped."
      fi
    fi
  fi
fi
