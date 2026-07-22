#!/usr/bin/env bash
# Render an s3-tests config from env, run the suite against ONE endpoint, and
# emit the sorted set of failing test ids to /results/<NAME>.txt.
# This knows nothing about ossproxy — it only talks to an S3 endpoint over HTTP.
set -euo pipefail

: "${NAME:?NAME required}"
: "${S3_HOST:?S3_HOST required}"
: "${S3_PORT:?S3_PORT required}"
: "${ACCESS_KEY:?ACCESS_KEY required}"
: "${SECRET_KEY:?SECRET_KEY required}"
S3_SECURE="${S3_SECURE:-False}"
TARGET="${S3TEST_TARGET:-s3tests/functional/test_s3.py}"

# The backend (e.g. MinIO) has one set of credentials, so every s3-tests user
# points at it. Tests that need genuinely distinct users fail the same way on
# both endpoints, so the backend-vs-sidecar diff cancels them out.
cat > /s3tests.conf <<EOF
[DEFAULT]
host = ${S3_HOST}
port = ${S3_PORT}
is_secure = ${S3_SECURE}
ssl_verify = False

[fixtures]
bucket prefix = s3compat-{random}-
iam name prefix = s3-tests-
iam path prefix = /s3-tests/

[s3 main]
display_name = main
user_id = s3compatmain
email = main@s3compat.test
api_name = default
access_key = ${ACCESS_KEY}
secret_key = ${SECRET_KEY}

[s3 alt]
display_name = alt
user_id = s3compatalt
email = alt@s3compat.test
access_key = ${ACCESS_KEY}
secret_key = ${SECRET_KEY}

[s3 tenant]
display_name = tenant
user_id = s3compattenant
email = tenant@s3compat.test
tenant = s3compat
access_key = ${ACCESS_KEY}
secret_key = ${SECRET_KEY}

[iam]
display_name = iam
user_id = s3compatiam
email = iam@s3compat.test
access_key = ${ACCESS_KEY}
secret_key = ${SECRET_KEY}

[iam root]
user_id = s3compatiamroot
email = iamroot@s3compat.test
access_key = ${ACCESS_KEY}
secret_key = ${SECRET_KEY}

[iam alt root]
user_id = s3compatiamaltroot
email = iamaltroot@s3compat.test
access_key = ${ACCESS_KEY}
secret_key = ${SECRET_KEY}
EOF

export S3TEST_CONF=/s3tests.conf
mkdir -p /results

# PYTEST_ARGS is a shell-style string because it crosses a Docker environment
# boundary. Parse it without eval so quoted -k expressions remain one argument
# and metacharacters can never execute in the runner.
mapfile -d '' -t extra_args < <(
    python3 -c 'import os, shlex, sys
for arg in shlex.split(os.environ.get("PYTEST_ARGS", "")):
    sys.stdout.buffer.write(arg.encode() + b"\0")'
)
for arg in "${extra_args[@]}"; do
    case "$arg" in
        -x | --exitfirst | --maxfail | --maxfail=*)
            echo "incomplete pytest runs are invalid for differential results: $arg" >&2
            exit 2
            ;;
    esac
done

# pytest exits nonzero whenever a test fails; we want the failure SET, not an
# abort, so drop -e around it. -rfE prints one "FAILED/ERROR <id> - <reason>"
# summary line per failure even under -q.
set +e
pytest "${TARGET}" -rfE --tb=no -q -p no:cacheprovider "${extra_args[@]}" \
    | tee "/results/${NAME}.log"
pipeline_status=("${PIPESTATUS[@]}")
set -e

pytest_status="${pipeline_status[0]}"
tee_status="${pipeline_status[1]}"
if (( tee_status != 0 )); then
    echo "failed to persist pytest output (tee exit ${tee_status})" >&2
    exit "${tee_status}"
fi

# Exit 1 means the suite ran and found ordinary test failures; those are the
# data this differential harness intentionally records. Every other non-zero
# exit is a broken run (collection error, internal error, usage error, or zero
# selected tests) and must not be reported as a successful candidate.
if (( pytest_status != 0 && pytest_status != 1 )); then
    echo "pytest did not complete a valid test run (exit ${pytest_status})" >&2
    exit "${pytest_status}"
fi

grep -E '^(FAILED|ERROR)' "/results/${NAME}.log" \
    | sed -E 's/^(FAILED|ERROR) //' \
    | awk '{print $1}' | sort -u > "/results/${NAME}.txt" || true

if (( pytest_status == 1 )) && [[ ! -s "/results/${NAME}.txt" ]]; then
    echo "pytest failed but emitted no extractable failure ids" >&2
    exit 2
fi

echo "wrote /results/${NAME}.txt ($(wc -l < "/results/${NAME}.txt" | tr -d ' ') failing tests)"
