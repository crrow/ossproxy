# 用 Pingora 实现 S3 sidecar proxy 的可行性

调研日期：2026-07-21  
调研基线：当前已发布的 Cloudflare Pingora **0.8.1**（commit [`719ef6cd`](https://github.com/cloudflare/pingora/tree/719ef6cd54e40b530127751bab6c1afc5ae815a8)，[crate 页面](https://docs.rs/crate/pingora-proxy/0.8.1)），并检查 2026-07-21 的 `main` commit [`e6e677fe`](https://github.com/cloudflare/pingora/tree/e6e677fe9b58555140ab7bd14feff035392b3530) 中尚未发布的后续变化。本文只引用 Pingora/Tokio/bytes/Hyper 官方源码或文档、Cloudflare 官方资料和 AWS 官方规范。

## 结论

**可以基于 Pingora 做 ossproxy，而且它很适合作为第一版代理内核；但不能把当前 Pingora 描述为严格的 zero-copy。**

Pingora 已经提供 sidecar proxy 最难且容易出错的通用部分：Tokio runtime、HTTP/1.x 与 HTTP/2 双向代理、TLS、upstream 连接池、请求生命周期钩子、流式 body、重试/失败处理和可观测性插入点。我们只需在这些钩子上实现路由、中心 STS 缓存、SigV4 重签和 S3 operation tracking。Pingora 官方将其定位为可编程的高性能代理框架，并声明已在 Cloudflare 规模下使用；但这个生产规模只能证明框架成熟度，**不能代替 ossproxy 自己的同机 sidecar benchmark**。[Pingora README](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/README.md#L5-L22)

严格 zero-copy 目前不成立：HTTP/1 downstream 读取 body 时显式调用 `Bytes::copy_from_slice`；代理路径还会为重试启用一个 64 KiB `FixedBuffer`，其中使用 `extend_from_slice` 再复制数据。`Bytes` 本身支持廉价 clone/slice 和共享底层内存，但使用 `Bytes` 并不自动消除 socket read、HTTP framing、TLS、retry buffer 或 SigV4 hashing 带来的复制。[HTTP/1 body copy](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora-core/src/protocols/http/v1/server.rs#L541-L551) · [retry buffer copy](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora-core/src/protocols/http/body_buffer.rs#L15-L59) · [`Bytes` 官方语义](https://docs.rs/bytes/latest/bytes/)

因此建议把第一阶段目标写成：**全程流式、O(chunk) 内存、无整对象聚合、尽量少分配/少复制，并以 benchmark 设 overhead gate**；不要把“零用户态复制”作为未经测量的事实。若 benchmark 证明 Pingora 的固定复制超过预算，再选择 patch Pingora 的 H1 body/retry 路径或改用 Hyper 自建代理循环。

## Negotiation Analysis

**Query Type:** Comparative / Cross-domain / Synthesis  
**Negotiation:** Enabled

### Source: Pingora 官方源码与文档

**Confidence:** HIGH  
**Findings:** runtime、协议、连接池、hook 顺序、body copy 和 retry buffer 均能从源码直接确认。  
**Gaps:** 没有 Pingora 与 Hyper 针对本项目 workload 的一手 head-to-head benchmark；vendor 对 `UNSIGNED-PAYLOAD`、aws-chunked 和 HTTP/2 的兼容性尚未实测。

### Source: AWS SigV4 官方规范

**Confidence:** HIGH（AWS S3）；MEDIUM（其他 S3-compatible vendor）  
**Findings:** 临时凭证、canonical request、payload hash 和 streaming chunk signature 的约束明确。  
**Gaps:** 阿里云 OSS、腾讯 COS、MinIO 等 vendor 的兼容差异必须建立实际 capability matrix，不能由 AWS 规范推导。

**Overall Confidence:** HIGH：Pingora 能承载该设计；HIGH：当前实现不是严格 zero-copy；MEDIUM：所有目标 vendor 可用同一套 SigV4 streaming 策略。

## 逐项核实

### 1. Runtime：是 Tokio

Pingora 有独立的 `pingora-runtime` crate，源码直接称其为 “Pingora tokio runtime”，使用 `tokio::runtime::Builder`；默认创建 Tokio multi-thread work-stealing runtime，也可以使用多个 Tokio current-thread runtime 组成的 no-steal 模式。[runtime 定义](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora-runtime/src/lib.rs#L15-L35) · [runtime flavor](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora-runtime/src/lib.rs#L234-L246) · [默认 multi-thread builder](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora-runtime/src/lib.rs#L417-L476)

对 ossproxy 的含义：中心 api-server STS 获取、DNS、TLS handshake、downstream/upstream I/O 都能放在同一 async runtime。任何 blocking SDK、磁盘操作或重 CPU 的 payload hash 不应直接堵塞 executor worker；STS client 必须是 async，重计算需测量后决定是否 offload。

### 2. Body：流式，但不等于严格 zero-copy

`ProxyHttp::request_body_filter` 每收到一个 body piece 调用一次，文档明确指出参数不是完整 body；响应侧也以 `Option<Bytes>` chunk 调用 filter。[request chunk hook](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora-proxy/src/proxy_trait.rs#L140-L159) · [response chunk hooks](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora-proxy/src/proxy_trait.rs#L447-L483)

HTTP/1 代理在发送 header 后用 `tokio::try_join!` 同时泵送 downstream request 与 upstream response，因此不是“先收完整请求再转发”。[HTTP/1 duplex streaming](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora-proxy/src/proxy_h1.rs#L101-L124) Pingora 的 phase 文档也明确说明 header 发出后进入双工模式，同时转发两个方向的 body。[request lifecycle](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/docs/user_guide/phase.md#L6-L13)

但当前数据路径有已确认的复制：

- HTTP/1 request body 从内部 buffer 暴露为 `Bytes` 时调用 `Bytes::copy_from_slice`；0.8.1 的 HTTP/1 upstream response 读路径也有同样的显式 copy。[request 源码](https://github.com/cloudflare/pingora/blob/719ef6cd54e40b530127751bab6c1afc5ae815a8/pingora-core/src/protocols/http/v1/server.rs#L425-L434) · [response 源码](https://github.com/cloudflare/pingora/blob/719ef6cd54e40b530127751bab6c1afc5ae815a8/pingora-core/src/protocols/http/v1/client.rs#L455-L459)
- H1/H2 proxy 都会调用 `enable_retry_buffering()`；buffer 上限是 64 KiB。[H1 启用点](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora-proxy/src/proxy_h1.rs#L101-L112) · [H2 启用点](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora-proxy/src/proxy_h2.rs#L179-L203) · [64 KiB 常量](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora-core/src/protocols/http/v1/common.rs#L28-L33)
- `FixedBuffer` 自己的 TODO 就提出未来改成 `Vec<Bytes>` 以做到 zero-copy；当前实现是 `extend_from_slice`。[源码](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora-core/src/protocols/http/body_buffer.rs#L17-L40)

所以可以确认的是“chunked streaming + bounded buffering + 部分 `Bytes` 所有权转移”，而不是端到端或内核级 zero-copy。TLS 加解密和需要 payload hash 的 SigV4 模式也天然要扫描全部字节。

### 3. HTTP、TLS 与连接池

Pingora 官方列出的能力是 downstream/upstream 两侧 HTTP/1/2、OpenSSL/BoringSSL/s2n-tls，以及标为 experimental 的 rustls；README 没有列出 HTTP/3/QUIC。[协议与 TLS](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/README.md#L10-L17) TLS feature 不是默认开启且同一构建只选择一个 provider；rustls feature 被明确标为 highly experimental。[TLS features](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora/Cargo.toml#L58-L108)

Upstream 连接在请求完成后自动进入 pool；只有 IP:port、scheme、SNI、证书与验证等 peer 属性一致才可复用，错误连接不复用。[pooling 文档](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/docs/user_guide/pooling.md#L1-L22) 底层 pool 声明针对高并发/高 RPS 优化，并带 lock-free hot pool。[pool 源码](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora-pool/src/lib.rs#L15-L28)

建议第一版允许 downstream HTTP/1.1/HTTP/2，但 **vendor upstream 固定 HTTP/1.1 + TLS**。原因不是性能，而是签名正确性：Pingora 的 H2 路径会在 `upstream_request_filter` 之后移除 `Host`、再映射为 `:authority`，源码同时指出 filter 没有直接修改 `:authority` 的 API。[H2 header rewrite](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora-proxy/src/proxy_h2.rs#L118-L149) AWS SigV4 要求 HTTP/1.1 签 `host` 或 HTTP/2 签 `:authority`；在完成 H2 SigV4 互操作测试前，H1 upstream 的 canonicalization 更可控。[AWS canonical headers](https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_sigv-create-signed-request.html#reference-sigv-create-signed-request-create-canonical-request)

### 4. `ProxyHttp` hooks 足够做 S3 operation tracking

`ProxyHttp` 为每个请求创建独立 `CTX`，并在生命周期各阶段调用 callback。[trait 与 CTX](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora-proxy/src/proxy_trait.rs#L41-L63)

建议映射如下：

| Hook | 用途 |
| --- | --- |
| `request_filter` | 解析 method/path/query 为 S3 operation，记录 tenant/bucket/key、开始时间、request id；取得 credential snapshot |
| `upstream_peer` | 根据中心控制面返回的 vendor endpoint/region 选择 peer |
| `upstream_request_filter` | 删除来访认证材料，写入 vendor Host 与 STS session token，生成最终 SigV4 |
| `request_body_filter` / `response_body_filter` | 只累计 chunk bytes；不要复制或记录对象内容 |
| `connected_to_upstream` / failure hooks | 记录是否复用连接、connect/TLS/error/retry 信息 |
| `logging` | 请求成功或致命失败都会到达，汇总 status、bytes、duration、error；写入 bounded async queue |

`logging` 的官方契约就是在完整响应发送成功或致命错误后收集 metrics/access log；实现为 async。[logging hook](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora-proxy/src/proxy_trait.rs#L502-L511) Pingora 实际 finish 路径会在释放资源前调用它。[finish 调用](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora-proxy/src/lib.rs#L423-L449)

为避免 tracking 成为数据面延迟源，`logging` 只构造小事件并 `try_send` 到有界 channel；磁盘/网络批量上报放后台 worker。队列满时采用明确策略（计数并丢弃非审计事件，或 fail-closed，仅由业务要求决定）。任何日志都不得包含 access key secret、session token、完整 `Authorization`、presigned query 或对象 body。

### 5. 中心 api-server STS：可以异步获取，但不应每请求远程获取

Pingora 的大多数 filters 是 async，可以执行额外 I/O；官方 phase 顺序是 `request_filter → upstream_peer → connect/reuse upstream → connected_to_upstream → upstream_request_filter → body`。[phase 顺序](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/docs/user_guide/phase.md#L15-L53)

因此技术上可以在 `request_filter`、`upstream_peer` 或 `upstream_request_filter` 中 await 中心 api-server，但推荐的热路径是：

1. 后台 credential manager 按 tenant/bucket/vendor 预取并在到期前带 jitter 刷新；共享状态发布不可变 credential snapshot。
2. `request_filter` 只做无锁/低竞争 cache read，把同一份 snapshot（access key id、secret、session token、expiration、region/service、endpoint、lease id）放进 request `CTX`。
3. cache miss/临近到期时，在 `request_filter` 用 singleflight 合并回源；这里发生在 upstream connect 之前，不会占着 vendor 连接等待控制面。
4. `upstream_peer` 使用 snapshot 中 endpoint/SNI 选 peer。
5. `upstream_request_filter` 在 Pingora 已完成 upstream header policy 后，对即将发送的 `RequestHeader` 重签。该 hook 明确允许修改 upstream headers。[hook 契约](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora-proxy/src/proxy_trait.rs#L313-L332)
6. 如果中心 api-server 不可用，只可使用仍在有效期且未进入 hard-expiry guard 的旧 snapshot；过期凭证必须 fail closed。401/403 只允许在能区分“凭证过期”和“业务无权限”时触发一次受控 refresh/retry，避免重放非幂等 upload。

临时凭证签名时必须携带 session token；AWS 要求 `X-Amz-Security-Token` 出现在 header 或 query 中，并说明服务可能要求将其纳入 canonical request。S3 的 SigV4 canonical request 还绑定 method、URI、query、headers 与 payload hash。[AWS temporary credentials 与 SigV4](https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_sigv-create-signed-request.html#reference-sigv-create-signed-request-temp-creds)

### 6. SigV4 与流式上传是最大的数据流风险

“只替换 `Authorization`”不够。代理必须删除客户端的旧 `Authorization`、`x-amz-date`、`x-amz-security-token` 及相关 presign 参数，然后对**实际发往 vendor 的** method、path、query、Host、`x-amz-*` headers 和 payload mode 重新 canonicalize/sign。AWS 会独立重算签名，任何 URI 编码、Host 或 header mutation 都会导致 `SignatureDoesNotMatch`。[SigV4 步骤与 canonical request](https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_sigv-create-signed-request.html)

不整对象 buffering 的可选策略：

- `GET/HEAD/DELETE` 等空 body：使用空 payload SHA-256。
- `PUT/UploadPart`：如果目标 vendor 支持，使用 `UNSIGNED-PAYLOAD`，可以先签 header 再原样流式转发。AWS S3 官方允许该 literal value，但其他 vendor 必须实测。[AWS S3 single-chunk signing](https://docs.aws.amazon.com/AmazonS3/latest/developerguide/sig-v4-header-based-auth.html)
- 如果客户端已提供可信的 `x-amz-content-sha256`（预计算的完整 payload hash），代理可将该值纳入新签名并流式转发；vendor 最终负责校验 body。若 proxy 自己要在发送 header 前算完整 hash，就必须先读完整 body，与 O(chunk) 内存目标冲突。
- 对 `STREAMING-AWS4-HMAC-SHA256-PAYLOAD`，每个 chunk signature 都依赖前一个 signature 和当前 STS signing key。来自旧/占位凭证的 aws-chunked body **不能仅改 header 后透传**；必须解析并重新编码/签名所有 chunks，产生额外 hash、HMAC、framing 与复制。[AWS streaming SigV4](https://docs.aws.amazon.com/AmazonS3/latest/developerguide/sigv4-streaming.html)

第一版建议明确协议边界：支持空 body、预计算 payload hash 和 capability-tested `UNSIGNED-PAYLOAD`；暂时拒绝 presigned URL 与已签名 aws-chunked 输入，直到实现并验证 streaming re-signer。否则“标准 S3 SDK 透明兼容”会在大文件上传时出现隐蔽缺口。

### 7. 已知限制与成熟度

- **HTTP/3：当前不支持。** 官方只承诺 HTTP/1/2；0.8.1 的 gateway 示例也明确写着不支持 H3。对本 sidecar 场景通常不是 blocker，因为本地 downstream 不需要 QUIC，vendor upstream 先用 H1/TLS。[README](https://github.com/cloudflare/pingora/blob/719ef6cd54e40b530127751bab6c1afc5ae815a8/README.md#L10-L17) · [gateway 示例](https://github.com/cloudflare/pingora/blob/719ef6cd54e40b530127751bab6c1afc5ae815a8/pingora-proxy/examples/gateway.rs#L80-L85)
- **WebSocket：支持 HTTP/1 upgrade proxying，但默认只规范化转发有效 WebSocket handshake，其他 HTTP/1 upgrade 默认不转发。** S3 数据面不依赖 WebSocket；不要把它当作通用任意 tunnel。[peer policy](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/docs/user_guide/peer.md#L39-L48)
- **Request buffering：不是整请求聚合，但 proxy 默认复制并保留前 64 KiB 用于 retry。** 这是当前 strict zero-copy 的直接反例，且大并发上传时会贡献可测 RSS/memory bandwidth。[buffer 启用与大小](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora-proxy/src/proxy_h1.rs#L101-L112) · [buffer implementation](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora-core/src/protocols/http/body_buffer.rs#L17-L40)
- **Crate maturity：仍是 0.x；当前 `pingora-proxy` manifest 为 edition 2021、MSRV 1.84，仓库采用 rolling six-month MSRV。** 应锁定 exact minor/patch 并在升级时跑协议与性能回归。[manifest](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora-proxy/Cargo.toml#L1-L13) · [MSRV policy](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/README.md#L60-L66)
- **TLS provider：** OpenSSL/BoringSSL/s2n 可选；rustls 目前官方仍标 experimental。Sidecar Linux 是官方 tier-1 环境。[system requirements](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/README.md#L49-L74) · [TLS features](https://github.com/cloudflare/pingora/blob/e6e677fe9b58555140ab7bd14feff035392b3530/pingora/Cargo.toml#L61-L108)
- **安全版本：** Cloudflare 在 Pingora 0.8.0 修复了多项 OSS HTTP/1 request-smuggling 问题；即使 sidecar 只监听 loopback，也不应使用旧版本，并应保留 framing/security regression tests。[Cloudflare 官方公告](https://blog.cloudflare.com/pingora-oss-smuggling-vulnerabilities/)

## 与直接 Hyper 实现的权衡

Hyper 也原生提供 streaming body：官方文档说明 client/server request/response 不完整 buffering，`Incoming` 是 `Bytes` receive stream，按需 poll 提供 backpressure。[Hyper body 文档](https://docs.rs/hyper/latest/hyper/body/) `hyper-util` 的 client 提供可复用的底层连接池。[Hyper client pool](https://docs.rs/hyper-util/latest/hyper_util/client/legacy/struct.Client.html)

| 维度 | Pingora | 直接 Hyper |
| --- | --- | --- |
| 代理完整性 | 已有双向 pump、header policy、pool、TLS、retry/failover、生命周期 hooks | 要自己组合 server/client body、TLS、pool、timeout、cancel、hop-by-hop sanitization、upgrade、retry |
| S3 定制 | `ProxyHttp` hook 足够，业务代码集中 | 完全可控，但通用代理状态机代码更多 |
| 内存/复制 | 流式；但已确认 H1 chunk copy + 64 KiB retry copy | `Incoming<Bytes>` 可直接映射到 upstream body，有机会减少应用层 copy；仍不保证 TLS/codec/syscall 零拷贝 |
| 性能把握 | Cloudflare 生产验证强，但没有本 workload 对 Hyper 的官方直接 benchmark | 更薄不等于更快；需要自己优化连接池、调度和 backpressure |
| 演进风险 | 0.x、rolling MSRV、部分 API/feature experimental | Hyper 1.x 核心 API 更底层稳定，但集成代码和维护面由我们承担 |

**选择建议：先用 Pingora。** 它显著降低“做出正确 HTTP proxy”的复杂度，且当前已知复制有清楚边界，适合通过基准量化。如果硬门槛是“相对直连 CPU/RSS/吞吐 overhead 必须低于某个数字”，正确决策依据应是三路 benchmark，而不是框架宣传：

1. SDK → vendor 直连；
2. SDK → Pingora ossproxy → vendor；
3. SDK → minimal Hyper prototype → vendor。

测试同时记录 p50/p95/p99 latency、throughput、proxy CPU、RSS、context switches、allocations、连接复用率和每字节 CPU；分别覆盖小对象高 QPS、大对象吞吐、multipart 并发、TLS 新建连接与 warm pool。若 Pingora 未达到 gate，再 profile 确认是 H1 copy、retry buffer、TLS、签名还是 tracking，而不是直接归因于框架。

## 推荐的第一版边界

- `ossproxy-runtime`：Pingora/Tokio server、shutdown、health。
- `ossproxy-proxy`：`ProxyHttp`、H1 vendor upstream、header policy、流式 body。
- `ossproxy-credentials`：中心 api-server client、STS snapshot、singleflight、proactive refresh、expiry guard。
- `ossproxy-signing`：vendor signer trait；先实现 AWS SigV4 header signing，显式声明 payload modes。
- `ossproxy-tracking`：operation classifier、per-request CTX、bounded event queue、metrics exporter。
- `ossproxy-bench`：直连/Pingora/Hyper A-B harness；性能 gate 从第一天进入 CI 或独立 benchmark pipeline。

在功能验证通过前关闭 Pingora cache/compression，避免改变 S3 的 ETag、Range、checksum 和 payload 语义。连接 pooling 保留；自动 retry 只允许在明确幂等或 body 可安全 replay 时启用。

## 尚未确认、必须通过 POC 回答

1. 每个目标 vendor 对 `UNSIGNED-PAYLOAD`、`x-amz-security-token`、path-style/virtual-host style、URI 编码和 multipart 的真实兼容性。
2. 目标语言 SDK 是否会向 sidecar 发送普通 payload hash、`UNSIGNED-PAYLOAD`、aws-chunked signed payload 或 presigned URL；这是“透明兼容”的关键输入。
3. Pingora H1→vendor 数据路径在目标 kernel、TLS provider、对象尺寸和并发下的实际 copy/alloc/CPU；源码只能证明存在复制，不能给出 overhead 数字。
4. STS api-server 的租户隔离键、刷新提前量、最大不可用窗口、撤销语义和 fail-open/fail-closed 规则。
5. tracking 是普通 telemetry 还是不可丢审计日志；两者对 backpressure 和可用性的设计完全不同。
