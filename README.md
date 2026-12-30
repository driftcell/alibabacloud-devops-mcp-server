# Yunxiao MCP Server

面向 Agent 的云效个人工具集。

官方云效 MCP Server 暴露了大量细粒度 API，直接接入既容易撑爆上下文窗口，又需要 Agent 反复多轮调用与拼接结果。本项目基于 [rmcp-router](https://github.com/driftcell/rmcp-router) 采用双层设计：

- **高频语义工具（direct-only）**：将个人上下文、项目概览、任务详情、月度工时封装为独立分组的 `McpRouter`（`Exposure::DIRECT`），直接在 `tools/list` 暴露并调用，不进 Code Mode；其中写工具包含状态流转、自定义字段填写和评论。
- **长尾按需编排（Code Mode）**：官方云效工具通过 `rmcp-router` 内置 Code Mode 的 `search_tools` 和 `execute_code` 按需检索并在沙箱中组合调用，避免全量工具定义污染上下文。

## 架构

![Yunxiao MCP Server 架构](docs/architecture.svg)

## 工具速览

| Tool | 说明 |
| --- | --- |
| `platform.about_me` | 获取当前用户与组织上下文 |
| `project.overview` | 获取项目进展与个人工作项概览 |
| `task.get` | 一次聚合工作项详情、评论、附件与关联关系 |
| `task.status_options` | 查询工作项所属工作流的全部候选状态（标注当前/默认状态） |
| `task.update_status` | 修改工作项状态（支持状态名称/ID），可同时填写 `问题原因` 与 `extra` 自定义字段并回读确认 |
| `task.add_comment` | 发表评论（默认 Markdown，支持 `parentId` 回复评论） |
| `effort.monthly` | 按月汇总个人登记工时 |
| `search_tools` | 按关键词检索或按命名空间浏览官方云效 MCP 工具（BM25F + `.d.ts`） |
| `execute_code` | 在沙箱中调用或组合编排官方云效 MCP 工具 |

## 快速开始

服务通过 Streamable HTTP 暴露 MCP 端点，提供三种使用方式：

### 1. 选择部署或试用方式

#### 方式一：一键部署到 Railway（推荐）

点击下方按钮，将独立实例部署到你自己的 Railway 账号（免装 Rust，Token 仅经过你自己的服务实例）：

[![Deploy on Railway](https://railway.com/button.svg)](https://railway.com/deploy/M2dtJX)

部署完成后，在 Railway 控制台获取生成的域名，MCP 端点为：

```text
https://<你的-railway-域名>/mcp
```

#### 方式二：在线试用（公共节点）

无需部署，可直接连接以下公共节点体验：

```text
https://alibabacloud-devops-mcp-server.up.railway.app/mcp
```

> 仅建议用于快速体验。公共节点不会存储或记录 Access Token，但日常使用或企业环境请务必通过方式一或方式三自行部署；节点在闲置休眠后，首次请求可能需要数秒唤醒。

#### 方式三：本地运行

需要安装 [Rust](https://www.rust-lang.org/)（1.100.1+）：

```bash
git clone https://github.com/driftcell/alibabacloud-devops-mcp-server.git
cd alibabacloud-devops-mcp-server
cargo run --release
```

服务默认监听：

```text
http://localhost:3000/mcp
```

服务内置基于 [asyncband](https://github.com/apache/asyncband) 的按用户限流：以 Bearer Token（哈希后）和站点为维度隔离令牌桶与并发信号量，不同用户互不争抢额度（OpenAPI 与上游 MCP 请求分别限流）。重试退避由 [backon](https://github.com/Xuanwo/backon) 驱动（指数退避 + jitter，优先遵守 `Retry-After`），每次重试独立获取限流许可且退避期间不占用并发信号量；非幂等写（评论 `POST`、上游 `tools/call`）只对 HTTP 429 重试，避免超时重试产生重复写入。可通过环境变量调整每个用户的 OpenAPI 限流额度：

| 环境变量 | 默认值 | 说明 |
| --- | --- | --- |
| `YUNXIAO_MAX_CONCURRENT_REQUESTS` | `6` | 云效 OpenAPI 最大并发 HTTP 请求数 |
| `YUNXIAO_MAX_QPS` | `10` | 云效 OpenAPI 每秒请求速率上限 |
| `YUNXIAO_RATE_BURST` | `10` | 令牌桶突发容量 |

### 2. 准备 Access Token

前往云效个人中心申请 Personal Access Token。申请步骤与所需权限请参考[官方仓库说明](https://github.com/aliyun/alibabacloud-devops-mcp-server)。

### 3. 接入 MCP 客户端

将以下配置添加到支持 Streamable HTTP 的 MCP 客户端中，替换为你的服务地址和 Access Token：

```json
{
  "mcpServers": {
    "yunxiao": {
      "url": "https://alibabacloud-devops-mcp-server.up.railway.app/mcp",
      "headers": {
        "Authorization": "Bearer <YOUR_ACCESS_TOKEN>"
      }
    }
  }
}
```

如果使用自部署或本地实例，请将 `url` 改为对应的 `https://<你的-railway-域名>/mcp` 或 `http://localhost:3000/mcp`。

**云效 Region 版**请在 `/mcp` 前加上组织标识：

```text
https://<你的服务域名>/<organization>/mcp
```

## 致谢

感谢 [Alibaba Cloud DevOps MCP Server](https://github.com/aliyun/alibabacloud-devops-mcp-server) 提供的底层云效 MCP 能力。本项目基于官方服务构建，面向个人高频工作流补充语义化封装与按需编排能力。
