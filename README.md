# Yunxiao MCP Server

面向 Agent 的云效个人工具集。

官方云效 MCP Server 暴露了大量细粒度 API，直接接入既容易撑爆上下文窗口，又需要 Agent 反复多轮调用与拼接结果。本项目采用双层设计：

- **高频语义工具**：将项目概览、任务详情、月度工时封装为高密度工具，一次调用直接返回可读结果。
- **长尾按需编排**：通过 `search` 和 `execute` 按需检索并组合调用官方 MCP 工具，避免全量工具定义污染上下文。

## 架构

![Yunxiao MCP Server 架构](docs/architecture.svg)

## 工具速览

| Tool | 说明 |
| --- | --- |
| `project.overview` | 获取项目进展与个人工作项概览 |
| `task.get` | 一次聚合工作项详情、评论、附件与关联关系 |
| `effort.monthly` | 按月汇总个人登记工时 |
| `search` | 按关键词检索官方云效 MCP 工具定义 |
| `execute` | 在沙箱中调用或组合编排官方 MCP 工具 |

## 快速开始

前置要求：[Rust](https://www.rust-lang.org/)（1.100.1+）。

### 1. 启动服务

```bash
git clone [https://github.com/driftcell/alibabacloud-devops-mcp-server.git](https://github.com/driftcell/alibabacloud-devops-mcp-server.git)
cd alibabacloud-devops-mcp-server
cargo run --release
```

服务默认通过 Streamable HTTP 监听 `http://localhost:3000/mcp`。

### 2. 准备 Access Token

前往云效个人中心生成 Personal Access Token，具体权限要求见[官方仓库说明](https://github.com/aliyun/alibabacloud-devops-mcp-server)。

### 3. 接入 MCP 客户端

将以下配置添加到支持 Streamable HTTP 的 MCP 客户端中，并替换 `<YOUR_ACCESS_TOKEN>`：

```json
{
  "mcpServers": {
    "yunxiao": {
      "url": "http://localhost:3000/mcp",
      "headers": {
        "Authorization": "Bearer <YOUR_ACCESS_TOKEN>"
      }
    }
  }
}
```

**云效 Region 版**请将 `url` 改为（将 `<organization>` 替换为你的组织 ID）：

```text
http://localhost:3000/<organization>/mcp
```

## 致谢

感谢 [Alibaba Cloud DevOps MCP Server](https://github.com/aliyun/alibabacloud-devops-mcp-server) 提供的底层云效 MCP 能力。本项目基于官方服务构建，面向个人高频工作流补充语义化封装与按需编排能力。
