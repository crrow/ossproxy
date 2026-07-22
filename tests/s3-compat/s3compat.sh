#!/usr/bin/env bash
# S3 compatibility harness: run ceph/s3-tests against an endpoint, then diff two
# runs to find what the sidecar broke.
#
#   ./s3compat.sh run  <name> <endpoint-url>   # -> results/<name>.txt
#   ./s3compat.sh diff <baseline> <candidate>  # regressions in candidate not baseline
#
# Typical flow:
#   ./s3compat.sh run  backend http://localhost:9000   # direct to backend
#   ./s3compat.sh run  proxy   http://localhost:9001   # through the sidecar
#   ./s3compat.sh diff backend proxy                   # sidecar-introduced failures
set -euo pipefail
cd "$(dirname "$0")"

IMAGE=ossproxy-s3compat
ACCESS_KEY="${ACCESS_KEY:-minioadmin}"
SECRET_KEY="${SECRET_KEY:-minioadmin}"

run() {
    local name="${1:?name}" url="${2:?endpoint-url}"
    local secure=False
    [[ "$url" == https://* ]] && secure=True
    local hostport="${url#*://}"; hostport="${hostport%%/*}"
    local host="${hostport%%:*}" port="${hostport##*:}"
    [[ "$host" == "$port" ]] && { [[ "$secure" == True ]] && port=443 || port=80; }
    # A container can't reach the host via localhost; use the docker host gateway.
    case "$host" in localhost | 127.0.0.1 | 0.0.0.0) host=host.docker.internal ;; esac

    docker build -q -t "$IMAGE" . >/dev/null
    mkdir -p results
    docker run --rm \
        --add-host=host.docker.internal:host-gateway \
        -e NAME="$name" -e S3_HOST="$host" -e S3_PORT="$port" -e S3_SECURE="$secure" \
        -e ACCESS_KEY="$ACCESS_KEY" -e SECRET_KEY="$SECRET_KEY" \
        -e S3TEST_TARGET="${S3TEST_TARGET:-}" -e PYTEST_ARGS="${PYTEST_ARGS:-}" \
        -v "$PWD/results:/results" \
        "$IMAGE"
}

diff_runs() {
    local baseline="results/${1:?baseline}.txt" candidate="results/${2:?candidate}.txt"
    local trust_boundary="intentional-auth-termination-differences.txt"
    [[ -f "$baseline" ]] || { echo "missing $baseline — run '$0 run $1 <url>' first" >&2; exit 2; }
    [[ -f "$candidate" ]] || { echo "missing $candidate — run '$0 run $2 <url>' first" >&2; exit 2; }
    [[ -f "$trust_boundary" ]] || { echo "missing $trust_boundary" >&2; exit 2; }

    # The sidecar terminates local caller authentication by design. Only that
    # narrow negative-test set is modeled; every functional difference remains
    # a regression and fails the gate.
    local candidate_only intentional unexpected
    candidate_only="$(comm -13 <(sort -u "$baseline") <(sort -u "$candidate"))"
    intentional="$(comm -12 \
        <(printf '%s\n' "$candidate_only" | sed '/^[[:space:]]*$/d' | sort -u) \
        <(sed '/^[[:space:]]*#/d; /^[[:space:]]*$/d' "$trust_boundary" | sort -u))"
    unexpected="$(comm -23 \
        <(printf '%s\n' "$candidate_only" | sed '/^[[:space:]]*$/d' | sort -u) \
        <(sed '/^[[:space:]]*#/d; /^[[:space:]]*$/d' "$trust_boundary" | sort -u))"

    if [[ -n "$intentional" ]]; then
        echo "intentional local-auth termination differences:"
        echo "$intentional"
    fi
    if [[ -z "$unexpected" ]]; then
        echo "no unexpected sidecar-introduced regressions"
    else
        echo "unexpected sidecar-introduced regressions:" >&2
        echo "$unexpected" >&2
        exit 1
    fi
}

case "${1:-}" in
    run)  shift; run "$@" ;;
    diff) shift; diff_runs "$@" ;;
    *) echo "usage: $0 run <name> <endpoint-url>  |  $0 diff <baseline> <candidate>" >&2; exit 2 ;;
esac
