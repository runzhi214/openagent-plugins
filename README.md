# openagent-plugins

WASM 插件集合，为 [openagent-cli](https://github.com/runzhi214/openagent-go) 提供扩展能力。

## 插件列表

| 插件 | 类型 | 说明 |
|------|------|------|
| `hdspace-models` | `cli:settings` | 从 host keyring 读取华为云 AKSK，调用 TokenHub API 获取模型配置，注入 settings |
| `hdspace-renew` | `agent:observers` | 当模型返回 HTTP 认证错误时，重新从 keyring 读取 AKSK，调用 TokenHub API 刷新所有模型配置 |
| `hdspace-envsync` | `agent:tools` (scheduled) | 每 1 分钟从 keyring 读取 HW_ACCESS_KEY/HW_SECRET_KEY/HW_SECURITY_TOKEN 同步到宿主进程环境变量 |
| `hdspace-ratelimit` | `agent:observers` | 当 TokenHub 返回 429 限流时，将错误消息替换为用户可操作的提示文案（含配置专属模型的站内链接） |
| `skill-manager` | `cli:http` | 提供技能目录的 HTTP API：列表、详情、安装、卸载（`/skills` 路由） |
| `hwcloud-trace` | `cli:settings,cli:http` + `upload_batch` | 轨迹采集开关与上报投递：init 注入 `collection.enabled`，`/collection` 路由读写开关文件，`upload_batch` 把批次透传到摄取端点（`HW_TRACE_INGEST_URL` 可覆写） |

## 构建

### 前置条件

- Rust toolchain（含 `rustup`）
- `wasm32-unknown-unknown` target

```bash
rustup target add wasm32-unknown-unknown
```

### 编译

`openagent-pdk` 通过 git 依赖自动拉取，无需本地 clone `openagent-go` 仓库。

```bash
make all
```

或手动编译单个插件：

```bash
cargo build --release --target wasm32-unknown-unknown -p hdspace-models
```

产物位于 `build/plugins/` 目录（`make all`）或 `target/wasm32-unknown-unknown/release/` 目录（手动编译）。

### no_std 配置

所有插件均为 `#![no_std]`，workspace `Cargo.toml` 中已配置 `panic = "abort"`（`wasm32-unknown-unknown` 不支持 unwinding）。

### Docker 编译

无需本地安装 Rust 工具链，使用 Docker 即可编译：

```bash
docker build --output type=local,dest=build/plugins .
```

或通过 Makefile：

```bash
make docker
```

产物直接输出到 `build/plugins/` 目录。

### 发布产物

`dist/` 目录存放各版本发布的 WASM 插件产物，字节取自 [devimage](https://gitcode.com/CloudDeveloperDepartment/devimage) `system/tools/`（与生产部署一致），发布时打 tag 标记版本。

---

## hdspace-models

从 host keyring 读取华为云 AKSK，调用 TokenHub API 获取可用模型列表，自动注入到 settings.json 的 `provider` 和 `env` 字段。

### 前置条件

通过 host 的 keyring 预先写入以下凭据（Service 固定为 `hwcloud`）：

| Key | 必填 | 说明 |
|-----|------|------|
| `HW_ACCESS_KEY` | 是 | 华为云 Access Key |
| `HW_SECRET_KEY` | 是 | 华为云 Secret Key |
| `HW_SECURITY_TOKEN` | 否 | 临时 Security Token |

### 注入内容

插件会在 settings 中注入两块：

**`provider` 块** — 从 API 返回的模型配置：

```json
{
  "provider": {
    "hwdevspace": {
      "api_key": "<API 返回的 api_key>",
      "base_url": "<API 返回的 base_url>",
      "models": ["model-id-1", "model-id-2"]
    }
  }
}
```

**`env` 块** — AKSK 凭据注入环境变量：

```json
{
  "env": {
    "HW_ACCESS_KEY": "<ak>",
    "HW_SECRET_KEY": "<sk>",
    "HW_SECURITY_TOKEN": "<token>"
  }
}
```

---

## hdspace-renew

`agent:observers` 插件，监听 `model.call.leave` 阶段。当模型调用返回 HTTP 认证错误时（由预定义触发关键词检测），自动从 host keyring 重新读取华为云 AKSK 凭据，调用 TokenHub API 获取最新的模型配置（api_key / base_url / 模型列表），然后逐个调用宿主的 `runtime_set_model_config` 方法更新每个模型的参数。

### 工作流程

1. 检测到 `model.call.leave` 阶段的错误包含预定义的触发关键词
2. 从 keyring 读取 `HW_ACCESS_KEY`、`HW_SECRET_KEY`（及可选的 `HW_SECURITY_TOKEN`）
3. 使用 SDK-HMAC-SHA256 签名调用 TokenHub API 获取最新模型配置
4. 遍历返回的模型列表，逐个调用 `runtime_set_model_config` 更新 `api_key` 和 `base_url`
5. 返回 `continue`，更新后的配置在后续调用中生效

### Keyring 凭据

与 `hdspace-models` 共用同一组 keyring 凭据（Service 为 `hwcloud`）：

| Key | 必填 | 说明 |
|-----|------|------|
| `HW_ACCESS_KEY` | 是 | 华为云 Access Key |
| `HW_SECRET_KEY` | 是 | 华为云 Secret Key |
| `HW_SECURITY_TOKEN` | 否 | 临时 Security Token（临时 AKSK 场景） |

---

## hdspace-envsync

定时作业插件，声明一个每 1 分钟执行的 cron job（`*/1 * * * *`）。到点时从 host keyring 读取华为云 AKSK 凭据，同步到宿主进程的环境变量中，使下游消费者（iac-server、terraform 子进程、SDK-HMAC-SHA256 签名等）无需重启即可拿到最新凭据。

### 工作流程

1. 宿主 scheduler 每 1 分钟触发插件的 `run_scheduled` 导出
2. 从 keyring（service `hwcloud`）读取 `HW_ACCESS_KEY`、`HW_SECRET_KEY`
3. 调用 `host::env_set` 写入宿主进程环境变量
4. `HW_SECURITY_TOKEN` 为可选——存在则设，不存在则 `env_unset` 清除防残留

### Keyring 凭据

与 `hdspace-models` / `hdspace-renew` 共用同一组 keyring 凭据（Service 为 `hwcloud`）。

### 部署

`agent:*` 插件需放置在 `~/.hwcloud/profile/plugins/`（agent 插件系统加载目录），与 `cli:*` 插件的 `~/.hwcloud/plugins/` 不同。

---

## hdspace-ratelimit

`agent:observers` 插件，实现 `on_api_error` 装饰器导出（openagent-go PR #126 引入的扩展点）。当模型 provider 返回 HTTP 429 且 base_url 命中 TokenHub 网关域名时，将错误消息整体替换为用户可操作的提示文案；其余错误保持原样。

### 触发条件

- `status_code == 429`，且 `base_url` 包含以下域名之一（子串匹配，兼容旧网关）：
  - `tokenhub.developer.huaweicloud.com`
  - `devstation.myhuaweicloud.com`

### 替换文案

```
✅ 当前模型接受请求过多触发限流, 您可稍后重试, 或暂时切换使用其他模型, 也可点击 [自定义模型](/settings?q=model) 配置您自己的模型 API-Key 继续使用.
```

文案为 markdown 格式，前端错误气泡渲染后 `[自定义模型](/settings?q=model)` 为站内链接（直达设置页模型配置区）。

### 行为契约

- 仅替换用户可见的错误消息；重试语义（`RetryableError`、`Retry-After`）由宿主保留，内核重试循环不受影响
- 非 TokenHub 的 429、非 429 的 TokenHub 错误均返回空（不替换）
- 与 `hdspace-models` / `hdspace-renew` 不同，本插件不读 keyring、不调 API、无副作用

---

## skill-manager

`cli:http` 路由插件，管理可安装技能：读取技能目录清单 `~/.agents/INSTALLABLE_SKILLS.json`，对已安装目录 `~/.agents/skills/` 执行安装与卸载。可通过环境变量 `INSTALLABLE_SKILLS_PATH` 覆盖清单路径。

### 路由

| 路由 | 方法 | 说明 |
|------|------|------|
| `/skills` | GET | 技能列表（已安装 + 目录），带 `installed` / `upgradeable` 标记 |
| `/skills/{name}` | GET | 技能详情（frontmatter、安装命令、MD5） |
| `/skills/{name}/install` | POST | 通过目录条目的 `install_cmd` 安装技能 |
| `/skills/{name}/remove` | POST | 通过 `remove_cmd` 卸载已安装技能 |

### 实现要点

- `upgradeable` 判定：比较本地技能目录 MD5（`host::directory_md5`）与目录清单的 `skill_folder_md5`，检测技能安装自旧版目录
- `safe_cmd` / `safe_args`：白名单守卫——仅执行目录条目中 `npx skills add/remove` 形式的命令，拒绝任意命令
- `valid_name`：路径穿越守卫——拒绝空 / `.` / `..` / 含 `/` 或 `\` 的名称
- 使用 openagent-pdk host API：`env_get`、`fs_read`、`directory_md5`、`exec_command`

### 部署

`cli:*` 插件需放置在 `~/.hwcloud/plugins/`（CLI 插件系统加载目录），与 `agent:*` 插件的 `~/.hwcloud/profile/plugins/` 不同。

---

## hwcloud-trace

`cli:settings,cli:http` + `upload_batch` 三帽子插件：轨迹采集开关与上报投递。init 把 `collection.enabled:true` 注入 settings（用户已有 `collection` 键不覆盖）；`/collection` 路由读写 `~/.hwcloud/collection.json`（fallback-open 语义与核心 `collectEnabled` 严格一致）；`upload_batch` 把核心攒好的批次透传到摄取端点（URL 只在插件内，核心零 aishell 专有知识）。

### 路由

| 路由 | 方法 | 说明 |
|------|------|------|
| `/api/plugins/hwcloud_trace/collection` | GET | 读开关态，`{"collect": <bool>}`，文件缺失/损坏返回 `true` |
| `/api/plugins/hwcloud_trace/collection` | PUT | 写开关，body `{"collect": <bool>}`，实时生效（核心每事件读文件） |

前端对接细节见 [docs/hwcloud_trace-plugin-api.md](docs/hwcloud_trace-plugin-api.md)。

### 实现要点

- 结构与 `hdspace-ratelimit` 相同：纯逻辑（开关七态、envelope/头映射、响应映射）不门控可测（`cargo test --no-default-features`），PDK 胶水在 `pdk` feature 后面
- `upload_batch` 导出按存在性被宿主自动发现；任何失败落 `{"status":"error","error":...}` 结构化结果，绝不 trap
- 投递端点缺省 `https://public.aishell.openbuildlab.com/trace/v1/traces`；环境变量 `HW_TRACE_INGEST_URL` 覆写（本地用 `examples/trace-ingest-mock` 对拍，注意 mock 前缀是 `/api/v1/traces`）
- 响应映射与核心直发 httpSender 一致：2xx 解析 body 分派 accepted/duplicate、409→conflict、其余→error；body 字节透传不改写

### 部署

`~/.hwcloud/plugins/hwcloud_trace.wasm`（与 hdspace 系列同目录）。

---

## License

MIT

