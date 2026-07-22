FROM python:3.11-slim@sha256:db3ff2e1800a8581e2c48a27c3995339d47bdf046da21c7627accd3d51053a93

# ceph/s3-tests cuts no releases. Pin the exact revision used by the acceptance
# baseline so backend/proxy comparisons remain reproducible over time.
ARG S3TESTS_REF=5522d1c351f75bc00ae0f64f742f3f095f5939d9

RUN apt-get update \
    && apt-get install -y --no-install-recommends git build-essential \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /opt
RUN git clone https://github.com/ceph/s3-tests.git \
    && cd s3-tests && git checkout "$S3TESTS_REF"

WORKDIR /opt/s3-tests
COPY requirements-lock.txt /requirements-lock.txt
RUN pip install --no-cache-dir -r /requirements-lock.txt \
    && pip install --no-cache-dir --no-deps -e .

COPY entrypoint.sh /entrypoint.sh
RUN chmod +x /entrypoint.sh
ENTRYPOINT ["/entrypoint.sh"]
