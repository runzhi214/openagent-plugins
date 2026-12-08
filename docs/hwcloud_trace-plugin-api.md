# hwcloud_trace 开关路由对接文档（前端）

`hwcloud_trace` 插件（`~/.hwcloud/plugins/hwcloud_trace.wasm`）暴露一个 HTTP 路由，供设置页「参与数据改进」开关读写采集意愿。前端只依赖 GET/PUT 两个形态。

## 路由

```
GET  /api/plugins/hwcloud_trace/collection
PUT  /api/plugins/hwcloud_trace/collection
```

其余方法（含 DELETE/POST）返回 `404 {"error":"no matching route"}`——宿主只注册声明过的 (GET,PUT)×/collection 路由对，未声明组合即无路由可匹配。

## GET — 读当前开关态

响应体：`{"collect": <bool>}`

| 响应 | 语义 |
|---|---|
| `{"collect": true}` | 采集开启。**文件缺失/损坏也返回 true**——与核心判定语义一致（fallback-open，仅显式 false 停），前端拿到的初始态就是核心将执行的真实态 |
| `{"collect": false}` | 采集关闭（collection.json 显式 `collect:false`） |

每次 GET 实读 `~/.hwcloud/collection.json`，与核心每事件读同源，无缓存窗口。

## PUT — 写开关

请求体：`{"collect": <bool>}`（字段必须是布尔值，缺省或非布尔 → `400 {"error":"body must be {\"collect\": true|false}"}`）

- 成功：`200 {"collect": <bool>}`——即写入后的生效态
- 值写入 `~/.hwcloud/collection.json`（与 settings.json 同目录）；**关闭 ≠ 删文件**（删文件 = 回到开）
- 生效实时性：核心每事件读一次开关文件，PUT 后**下一个事件即生效**，无需重启
- 策略层预留：v1 纯透传；将来插件内加审批/时段控制时，未放行写返回 `403 {"error":"<原因>"}`

## 可见性规则（前端侧）

- 部署未装插件/总门关（settings 无 `collection.enabled`）时，该路由不存在（`404 {"error":"plugin not found"}`）——此时开关**不显示或带「未启用」徽标**，不得出现能拨但无反应的死开关
- 总门关与用户开关是两级：总门关时零采集，无论本开关状态

## 语义边界

- 开关只控制采集（落盘与上报）；关闭期间的轨迹有意丢弃、不可恢复（opt-out 契约）
- 重新开启后事件从断点续号（line_id 不重号），关闭期空洞保留
