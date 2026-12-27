# LADON 登录代理（Vercel）

LADON 本机应用（CLI / 图形界面）用来完成 Google 云端硬盘授权的服务端部分。它是独立的 Vercel 项目，与 `server/vercel`（身份与租户控制面）分开部署。

## 它做什么，不做什么

- 做：持有 Google **Web 应用**类 OAuth 客户端的 ID 与密钥，代替本机完成授权码换取令牌；把刷新令牌**加密后**只交给发起登录的那台设备。
- 不做：不保存任何用户的刷新令牌或访问令牌；不存用户资料；不做多用户注册、审批或限速（见下文「限制」）。
- 本机仍负责用 DPAPI 保存收到的刷新令牌，`ladon google-login` 的既有行为不变。

## 端点

| 方法 | 路径 | 作用 |
|---|---|---|
| GET | `/api/health` | 健康检查，返回 `configured` 布尔值，不泄露配置内容。 |
| GET | `/api/v1/login/start?port=&pk=&state=&mode=` | 校验设备参数，封装登录事务，302 跳转到 Google 授权页。 |
| GET | `/api/v1/login/callback?code=&state=` | Google 回调。换取令牌，加密交给设备，302 到 `http://127.0.0.1:<port>/`。 |

参数：
- `port`：设备本机回环监听端口，1024–65535。
- `pk`：设备临时 P-256 公钥，base64url，65 字节未压缩点。
- `state`：设备生成的随机数，16–128 个 base64url 字符，原样回传以便设备核对。
- `mode`：`drive_file`（默认，对应 `drive.file`）或 `drive_appdata`（对应 `drive.appdata`）。

## 登录流程

1. 设备生成 P-256 密钥对与 `state`，开启 `127.0.0.1:<port>` 监听，打开浏览器访问 `start`。
2. 服务端生成 PKCE 校验码，把 `{pk, port, state, mode, 校验码, 时间}` 用服务端密钥加密后放进 Google 的 `state`。服务端不存任何登录记录。
3. 用户在 Google 完成授权。Google 回调服务端 `callback`。
4. 服务端解开 `state`（认证失败则直接返回 400 页面，不跳转），用客户端密钥与 PKCE 校验码换取令牌。
5. 服务端用临时 ECDH 与设备公钥派生 AES-256-GCM 密钥，加密 `{v, mode, scope, refresh_token}`，跳转到 `http://127.0.0.1:<port>/?state=…&epk=…&sealed=…`。
6. 设备用自己的私钥解密，核对 `state` 后用 DPAPI 保存刷新令牌。

只有能认证的事务才能决定跳转端口，因此回调不能被引导到任意地址。失败时回传的都是固定错误码：`access_denied`、`authorization_failed`、`invalid_request`、`expired`、`insufficient_scope`、`token_exchange_failed`、`no_refresh_token`。Google 的响应正文不回传、不记录。

## 设备端协议（给 LADON 客户端实现者）

与 `tests/helpers/device-client.ts` 一致：

- `epk` 为服务端临时公钥（65 字节未压缩点，base64url）。
- 共享密钥 = ECDH(设备私钥, epk)，取 32 字节。
- AES 密钥 = HKDF-SHA256(ikm = 共享密钥, salt = epk 原始字节 ‖ 设备公钥原始字节, info = `ladon-login-v1 device-payload`)，输出 32 字节。
- `sealed` = 12 字节 IV ‖ 密文 ‖ 16 字节 GCM 标签。AAD = UTF-8 的 `ladon-login-v1|<state>`。
- 明文为 UTF-8 JSON：`{"v":1,"mode":"drive_file|drive_appdata","scope":"…","refresh_token":"…"}`。

## 环境变量（Vercel 项目设置）

| 名称 | 说明 |
|---|---|
| `GOOGLE_CLIENT_ID` | Google Web 应用类 OAuth 客户端 ID。 |
| `GOOGLE_CLIENT_SECRET` | 同一客户端的密钥。必须设为 Sensitive。 |
| `LOGIN_PUBLIC_BASE_URL` | 部署的公开地址，如 `https://ladon-login-agent.vercel.app`。须为 https，不带路径。 |
| `LOGIN_STATE_SECRET` | 至少 32 字节的 base64url 随机值，用于加密登录事务。轮换会使进行中的登录失效。 |

任一缺失时，所有登录请求返回 503，不会以部分配置继续。

## Google 云端一次性设置

1. Google Cloud 控制台 → API 和服务 → 启用 **Google Drive API**。
2. OAuth 同意屏幕：填写应用名称；如果保持「测试」状态，把你的 Google 账号加入「测试用户」。
3. 凭据 → 创建 OAuth 客户端 ID → 类型选 **Web 应用**（不是「桌面应用」，因为密钥留在服务端）。
4. 已获授权的重定向 URI 添加：`https://<你的域名>/api/v1/login/callback`。本地测试另加 `http://localhost:3000/api/v1/login/callback`。
5. 把客户端 ID 与密钥填入上面的环境变量。

## 本地开发与测试

```powershell
cd server\login-agent
npm install
npm run typecheck
npm test
npm run dev
```

`npm test` 运行加解密、设备密钥校验与整条登录往返（Google 调用使用注入的假实现，不访问网络）。

## 部署（Vercel）

```powershell
cd server\login-agent
vercel link --yes --project ladon-login-agent
vercel env add GOOGLE_CLIENT_ID production
vercel env add GOOGLE_CLIENT_SECRET production --sensitive
vercel env add LOGIN_PUBLIC_BASE_URL production
vercel env add LOGIN_STATE_SECRET production --sensitive
vercel deploy --prod --yes
```

`LOGIN_STATE_SECRET` 应在本机用随机数生成，不要写进仓库。

## 限制

- 没有速率限制、没有防滥用、没有用户注册与审批。它是为单用户或受信任团队准备的最小服务，不能直接作为面向公众的多租户认证服务。
- 刷新令牌会在服务端内存中短暂经过（换取后立即加密转交），这是授权码模式不可避免的。服务端不写入存储，也不记录。
- 没有聊天、文件或 Drive 内容的访问能力；它只接触 OAuth 授权码与令牌。
- 登录事务有效期 10 分钟，接受 60 秒的时钟偏差。
