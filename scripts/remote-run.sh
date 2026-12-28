#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

REMOTE_HOST="${CONCIR_REMOTE_HOST:-kevin@192.168.188.1}"
REMOTE_DIR="${CONCIR_REMOTE_DIR:-~/concir-remote}"
SESSION_NAME="${CONCIR_MUTAGEN_SESSION:-concir-remote}"
TOOLCHAIN="${CONCIR_REMOTE_TOOLCHAIN:-}"
SCENARIO="test"
COMMAND=""
PULL_PATH=""
NO_SYNC=0
DRY_RUN=0
EXTRA_ARGS=()

usage() {
    cat <<'EOF'
Usage: ./scripts/remote-run.sh [OPTIONS] [SCENARIO] [-- EXTRA_ARGS...]

Synchronize this repository to a remote Linux host via Mutagen and execute
cargo or custom scenarios over SSH.

Scenarios:
  test         Run `cargo test --workspace [EXTRA_ARGS...]` (default)
  clippy       Run `cargo clippy --workspace --all-targets -- -D warnings [EXTRA_ARGS...]`
  check        Run `cargo check --workspace --all-targets [EXTRA_ARGS...]`
  bench        Run `cargo test -p concir-cli --test bench_suite -- --nocapture [EXTRA_ARGS...]`
  unipn-test   Run `cargo test --manifest-path third_party/UniPN/Cargo.toml --all-features [EXTRA_ARGS...]`
  unipn-fuzz   Run `cargo +nightly fuzz run [TARGET] -- -max_total_time=[SECS] [REST...]`
               (defaults: TARGET=roundtrip_json, SECS=60)
  exec         Run the shell command supplied via --command
  sync-only    Ensure the Mutagen session exists and flush local changes to remote
  sync-status  Show status of the Mutagen session
  sync-pause   Pause the Mutagen session
  sync-stop    Terminate the Mutagen session

Options:
  --host HOST          Remote SSH target (default: $CONCIR_REMOTE_HOST or kevin@192.168.188.1)
  --dir DIR            Remote workspace directory (default: $CONCIR_REMOTE_DIR or ~/concir-remote)
  --session NAME       Mutagen session name (default: $CONCIR_MUTAGEN_SESSION or concir-remote)
  --toolchain NAME     Set RUSTUP_TOOLCHAIN on the remote host (default: $CONCIR_REMOTE_TOOLCHAIN)
  --command CMD        Custom bash command to execute on the remote host (sets scenario to exec if default)
  --pull RELPATH       Copy RELPATH back from the remote workspace into the local repository via scp -r
  --no-sync            Skip Mutagen create/resume/flush before executing
  --dry-run            Print planned Mutagen/SSH/SCP actions without executing them
  -h, --help           Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --host)
            REMOTE_HOST="${2:?missing value for --host}"
            shift 2
            ;;
        --dir)
            REMOTE_DIR="${2:?missing value for --dir}"
            shift 2
            ;;
        --session)
            SESSION_NAME="${2:?missing value for --session}"
            shift 2
            ;;
        --toolchain)
            TOOLCHAIN="${2:?missing value for --toolchain}"
            shift 2
            ;;
        --command)
            COMMAND="${2:?missing value for --command}"
            shift 2
            ;;
        --pull)
            PULL_PATH="${2:?missing value for --pull}"
            shift 2
            ;;
        --no-sync)
            NO_SYNC=1
            shift
            ;;
        --dry-run)
            DRY_RUN=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        --)
            shift
            EXTRA_ARGS=("$@")
            break
            ;;
        test|clippy|check|bench|unipn-test|unipn-fuzz|exec|sync-only|sync-status|sync-pause|sync-stop)
            SCENARIO="$1"
            shift
            ;;
        *)
            echo "Unknown argument: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [[ -n "${COMMAND}" && "${SCENARIO}" == "test" ]]; then
    SCENARIO="exec"
fi

if [[ "${SCENARIO}" == "exec" && -z "${COMMAND}" ]]; then
    echo "Scenario 'exec' requires --command." >&2
    exit 2
fi

normalize_remote_dir_bash() {
    local dir="${1%/}"
    if [[ "${dir}" == "~" || -z "${dir}" ]]; then
        printf '%s' '$HOME'
    elif [[ "${dir}" == "~/"* ]]; then
        printf '%s' "\$HOME/${dir#~/}"
    else
        printf '%s' "${dir}"
    fi
}

normalize_remote_dir_scp() {
    local dir="${1%/}"
    if [[ "${dir}" == "~" || -z "${dir}" ]]; then
        printf '%s' '.'
    elif [[ "${dir}" == "~/"* ]]; then
        printf '%s' "${dir#~/}"
    else
        printf '%s' "${dir}"
    fi
}

quote_args() {
    local out=""
    local arg q
    for arg in "$@"; do
        q="${arg//\'/\'\\\'\'}"
        if [[ -n "${out}" ]]; then
            out+=" "
        fi
        out+="'${q}'"
    done
    printf '%s' "${out}"
}

SSH_OPTS=(-o BatchMode=yes -o ConnectTimeout=10)

ensure_mutagen_synced() {
    local beta="${REMOTE_HOST}:${REMOTE_DIR}"
    if [[ "${DRY_RUN}" -eq 1 ]]; then
        echo "[remote-run] Dry-run Mutagen sync for session '${SESSION_NAME}': ${REPO_ROOT} -> ${beta}"
        echo "[remote-run] Would ensure daemon running, create session if absent, resume if paused, and run: mutagen sync flush ${SESSION_NAME}"
        return 0
    fi

    mutagen daemon start

    if ! mutagen sync list "${SESSION_NAME}" >/dev/null 2>&1; then
        echo "[remote-run] Creating Mutagen session '${SESSION_NAME}': ${REPO_ROOT} -> ${beta}"
        mutagen sync create \
            --name "${SESSION_NAME}" \
            --mode one-way-replica \
            --ignore-vcs \
            --ignore .git \
            --ignore /target \
            --ignore /third_party/UniPN/target \
            --ignore /third_party/UniPN/fuzz/target \
            --ignore /third_party/UniPN/fuzz/corpus \
            --ignore /third_party/UniPN/fuzz/artifacts \
            --ignore .DS_Store \
            --ignore '*.swp' \
            --compression zstandard \
            --default-file-mode-beta 0644 \
            --default-directory-mode-beta 0755 \
            "${REPO_ROOT}" \
            "${beta}"
    else
        local paused
        paused="$(mutagen sync list "${SESSION_NAME}" --template '{{range .}}{{.Paused}}{{end}}' 2>/dev/null || true)"
        if [[ "${paused}" == "true" ]]; then
            echo "[remote-run] Resuming paused Mutagen session '${SESSION_NAME}'"
            mutagen sync resume "${SESSION_NAME}"
        fi
    fi

    echo "[remote-run] Flushing Mutagen session '${SESSION_NAME}'"
    local flush_ok=0
    for _ in $(seq 1 30); do
        if mutagen sync flush "${SESSION_NAME}"; then
            flush_ok=1
            break
        fi
        sleep 1
    done
    if [[ "${flush_ok}" -ne 1 ]]; then
        echo "Failed to flush Mutagen session '${SESSION_NAME}'." >&2
        return 1
    fi
}

case "${SCENARIO}" in
    sync-only)
        ensure_mutagen_synced
        exit 0
        ;;
    sync-status)
        mutagen sync list "${SESSION_NAME}"
        exit $?
        ;;
    sync-pause)
        if [[ "${DRY_RUN}" -eq 1 ]]; then
            echo "[remote-run] Dry-run: mutagen sync pause ${SESSION_NAME}"
            exit 0
        fi
        mutagen sync pause "${SESSION_NAME}"
        exit $?
        ;;
    sync-stop)
        if [[ "${DRY_RUN}" -eq 1 ]]; then
            echo "[remote-run] Dry-run: mutagen sync terminate ${SESSION_NAME}"
            exit 0
        fi
        mutagen sync terminate "${SESSION_NAME}"
        exit $?
        ;;
esac

REMOTE_DIR_BASH="$(normalize_remote_dir_bash "${REMOTE_DIR}")"
REMOTE_DIR_SCP="$(normalize_remote_dir_scp "${REMOTE_DIR}")"

if [[ "${NO_SYNC}" -eq 0 ]]; then
    ensure_mutagen_synced
fi

WORKSPACE_FLAG=" --workspace"
for arg in "${EXTRA_ARGS[@]+"${EXTRA_ARGS[@]}"}"; do
    case "${arg}" in
        -p|--package|--package=*|-p?*)
            WORKSPACE_FLAG=""
            break
            ;;
    esac
done

QUOTED_EXTRA=""
if [[ "${#EXTRA_ARGS[@]}" -gt 0 ]]; then
    QUOTED_EXTRA="$(quote_args "${EXTRA_ARGS[@]}")"
fi

case "${SCENARIO}" in
    test)
        SCENARIO_CMD="cargo test${WORKSPACE_FLAG}${QUOTED_EXTRA:+ ${QUOTED_EXTRA}}"
        ;;
    clippy)
        SCENARIO_CMD="cargo clippy${WORKSPACE_FLAG} --all-targets -- -D warnings${QUOTED_EXTRA:+ ${QUOTED_EXTRA}}"
        ;;
    check)
        SCENARIO_CMD="cargo check${WORKSPACE_FLAG} --all-targets${QUOTED_EXTRA:+ ${QUOTED_EXTRA}}"
        ;;
    bench)
        SCENARIO_CMD="cargo test -p concir-cli --test bench_suite -- --nocapture${QUOTED_EXTRA:+ ${QUOTED_EXTRA}}"
        ;;
    unipn-test)
        SCENARIO_CMD="cargo test --manifest-path third_party/UniPN/Cargo.toml --all-features${QUOTED_EXTRA:+ ${QUOTED_EXTRA}}"
        ;;
    unipn-fuzz)
        TARGET="${EXTRA_ARGS[0]:-roundtrip_json}"
        SECS="${EXTRA_ARGS[1]:-60}"
        REST_ARGS=()
        if [[ "${#EXTRA_ARGS[@]}" -gt 2 ]]; then
            REST_ARGS=("${EXTRA_ARGS[@]:2}")
        fi
        QUOTED_TARGET="$(quote_args "${TARGET}")"
        QUOTED_TIME="$(quote_args "-max_total_time=${SECS}")"
        QUOTED_REST=""
        if [[ "${#REST_ARGS[@]}" -gt 0 ]]; then
            QUOTED_REST="$(quote_args "${REST_ARGS[@]}")"
        fi
        SCENARIO_CMD="(cd third_party/UniPN && cargo +nightly fuzz run ${QUOTED_TARGET} -- ${QUOTED_TIME}${QUOTED_REST:+ ${QUOTED_REST}})"
        ;;
    exec)
        SCENARIO_CMD="${COMMAND}"
        ;;
esac

REMOTE_SCRIPT="set -euo pipefail
export PATH=\"\$HOME/.cargo/bin:\$HOME/.local/bin:/usr/local/bin:\$PATH\""
if [[ -n "${TOOLCHAIN}" ]]; then
    QUOTED_TC="$(quote_args "${TOOLCHAIN}")"
    REMOTE_SCRIPT+="
export RUSTUP_TOOLCHAIN=${QUOTED_TC}"
fi
REMOTE_SCRIPT+="
cd \"${REMOTE_DIR_BASH}\"
${SCENARIO_CMD}
"

REMOTE_EXIT=0
if [[ "${DRY_RUN}" -eq 1 ]]; then
    echo "[remote-run] Dry-run remote script on ${REMOTE_HOST}:"
    printf '%s' "${REMOTE_SCRIPT}"
else
    echo "[remote-run] Running scenario '${SCENARIO}' on ${REMOTE_HOST}:${REMOTE_DIR}"
    set +e
    printf '%s' "${REMOTE_SCRIPT}" | ssh "${SSH_OPTS[@]}" "${REMOTE_HOST}" "bash -s"
    REMOTE_EXIT=$?
    set -e
fi

if [[ -n "${PULL_PATH}" ]]; then
    REL="${PULL_PATH#./}"
    REL="${REL#/}"
    CLEAN_REL="${REL%/}"
    if [[ -z "${CLEAN_REL}" || "${CLEAN_REL}" == ".." || "${CLEAN_REL}" == "../"* || "${CLEAN_REL}" == *"/../"* ]]; then
        echo "Invalid --pull relative path '${PULL_PATH}'." >&2
        exit 2
    fi
    LOCAL_PARENT="$(dirname "${REPO_ROOT}/${CLEAN_REL}")"
    PULL_SRC="${REMOTE_HOST}:${REMOTE_DIR_SCP}/${CLEAN_REL}"
    if [[ "${DRY_RUN}" -eq 1 ]]; then
        echo "[remote-run] Dry-run pull: scp -r -o BatchMode=yes -o ConnectTimeout=10 ${PULL_SRC} ${LOCAL_PARENT}"
    else
        mkdir -p "${LOCAL_PARENT}"
        echo "[remote-run] Pulling ${PULL_SRC} -> ${LOCAL_PARENT}"
        set +e
        scp -r "${SSH_OPTS[@]}" "${PULL_SRC}" "${LOCAL_PARENT}"
        PULL_EXIT=$?
        set -e
        if [[ "${PULL_EXIT}" -ne 0 && "${REMOTE_EXIT}" -eq 0 ]]; then
            REMOTE_EXIT="${PULL_EXIT}"
        fi
    fi
fi

exit "${REMOTE_EXIT}"
