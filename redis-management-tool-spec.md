# Redis Management Tool --- Product Specification

## 1. Overview

A Windows-oriented Redis management and performance tool combining:

-   Redis server management
-   Real-time performance monitoring
-   Key and data inspection
-   Memory analysis
-   Slow command analysis
-   Client monitoring
-   Replication monitoring
-   Persistence monitoring
-   Configuration management
-   Performance diagnostics
-   Alerts
-   Audit logging
-   Windows host/process monitoring

The core product goal is:

> **Manage Redis, understand Redis health, and identify why Redis is
> slow or unhealthy.**

------------------------------------------------------------------------

# 2. Core Architecture

``` text
                    Web UI
                      |
                HTTPS / WebSocket
                      |
                Management API
                      |
              +-------+--------+
              |                |
         Redis Manager     Windows Agent
              |                |
              v                v
           Redis          Windows Server
```

For multiple Redis servers:

``` text
                 Management Server
                        |
          +-------------+-------------+
          |             |             |
          v             v             v
       Agent 01      Agent 02      Agent 03
          |             |             |
       Redis A        Redis B        Redis C
```

## Components

### Web UI

Responsible for:

-   Dashboard
-   Server management
-   Key browser
-   Performance charts
-   Alerts
-   Configuration
-   Audit logs

### Management API

Responsible for:

-   Authentication
-   Authorization
-   Redis operations
-   Policy enforcement
-   Audit logging
-   Alert evaluation
-   WebSocket updates

### Redis Manager

Responsible for:

-   Redis connections
-   INFO collection
-   Slowlog
-   Keyspace inspection
-   Memory analysis
-   Client monitoring
-   Replication monitoring
-   Persistence monitoring
-   Configuration

### Windows Agent

Responsible for Windows-specific metrics:

-   Redis process
-   Windows Service state
-   CPU
-   Memory
-   Disk I/O
-   Network
-   Process handles
-   Process threads
-   Windows Event Log

------------------------------------------------------------------------

# 3. Server Connection Manager

Support multiple Redis instances.

## Server fields

-   Name
-   Host
-   Port
-   TLS enabled
-   Username
-   Authentication method
-   Redis database
-   Connection status
-   Redis version
-   Last seen
-   Agent status

Example:

``` text
Redis Servers

[GREEN] Production
        10.0.0.10:6379

[GREEN] Cache
        10.0.0.11:6379

[RED] Redis Replica
      10.0.0.12:6379
```

## Actions

-   Connect
-   Disconnect
-   Test connection
-   View server information
-   Restart Redis
-   Shutdown Redis
-   Flush database

Destructive operations must require explicit confirmation.

------------------------------------------------------------------------

# 4. Real-Time Dashboard

## Primary metrics

-   Commands/sec
-   Total commands
-   Connected clients
-   Blocked clients
-   Rejected connections
-   Memory used
-   Memory peak
-   Memory fragmentation ratio
-   Hit ratio
-   Miss ratio
-   Evicted keys
-   Expired keys
-   Keyspace size
-   Network input
-   Network output
-   CPU usage
-   Persistence status
-   Replication status
-   Redis uptime

Example:

``` text
REDIS HEALTH

Status              HEALTHY
Version             7.x
Uptime              18d 04h
Memory              2.8 GB / 8 GB
Memory Usage        35%
Connected Clients   142
Ops/sec             8,421
Hit Rate            97.8%
Evicted Keys        0
Blocked Clients     0

CPU                 31%
Network In          42 MB/s
Network Out         61 MB/s
```

## Dashboard requirements

-   Real-time updates
-   Configurable refresh interval
-   Time-series charts
-   Last 1 minute
-   Last 5 minutes
-   Last 1 hour
-   Last 24 hours
-   Custom time range

------------------------------------------------------------------------

# 5. Key Browser

## Supported Redis data types

-   String
-   Hash
-   List
-   Set
-   Sorted Set
-   Stream
-   Bitmap
-   HyperLogLog
-   RedisJSON when available

## Browser features

-   Database selector
-   Key search
-   Prefix filtering
-   Type filtering
-   TTL filtering
-   Memory filtering
-   Pagination
-   Sort by key
-   Sort by TTL
-   Sort by memory
-   Refresh

Example:

``` text
Redis
├── DB0
│   ├── user:1001
│   ├── session:abc123
│   ├── cache:product:991
│   └── queue:email
├── DB1
└── DB2
```

## Search examples

``` text
user:*
session:*
cache:product:*
```

Avoid blocking the Redis server with an unrestricted `KEYS *` operation
in production.

Prefer incremental scanning such as `SCAN`.

------------------------------------------------------------------------

# 6. Key Inspector

When a key is selected, show:

-   Key name
-   Data type
-   Memory usage
-   TTL
-   Value
-   Database
-   Encoding where available

Example:

``` text
KEY

user:10001

Type       HASH
Memory     1.82 KB
TTL        3421 sec

Fields

name       Tsuyu
email      ...
role       admin
created    ...
```

## Actions

-   Edit
-   Delete
-   Rename
-   Set TTL
-   Remove TTL
-   Duplicate
-   Export
-   Copy value

Large values must not be loaded entirely by default.

Use pagination or chunking where supported.

------------------------------------------------------------------------

# 7. TTL Management

Provide TTL analysis.

## Metrics

-   Keys expiring in \< 1 minute
-   Keys expiring in \< 5 minutes
-   Keys without expiration
-   Average TTL
-   TTL distribution

Example:

``` text
TTL ANALYSIS

Expired < 1 min       12,421
Expired < 5 min       42,981
No expiration         184,291
```

Detect potentially problematic patterns:

``` text
WARNING

184k keys have no TTL.

Review whether these keys are expected
to persist indefinitely.
```

Allow grouping by key prefix.

------------------------------------------------------------------------

# 8. Memory Analyzer

Memory analysis is a core feature.

## Metrics

-   Used memory
-   Peak memory
-   Dataset memory
-   Memory overhead
-   Fragmentation ratio
-   Allocator statistics
-   Memory by database
-   Memory by prefix
-   Largest keys
-   Average key size

Example:

``` text
MEMORY

Used                  2.8 GB
Peak                  4.1 GB
Fragmentation         1.21

Top memory consumers

cache:product:*       812 MB
session:*              431 MB
user:*                 281 MB
queue:*                172 MB
```

## Large key detection

Example:

``` text
WARNING

Large key detected

Key: cache:catalog
Size: 48.2 MB
Type: STRING
```

The tool should provide an inspection workflow rather than automatically
deleting large keys.

------------------------------------------------------------------------

# 9. Slowlog

Use Redis `SLOWLOG`.

## Display

-   Timestamp
-   Duration
-   Command
-   Arguments
-   Client information where available
-   Frequency

Example:

``` text
SLOW COMMANDS

GET                  12 ms
HGETALL              18 ms
ZRANGE               31 ms
EVAL                 82 ms
```

## Filters

-   1 ms

-   10 ms

-   100 ms

-   Custom threshold

------------------------------------------------------------------------

# 10. Command Monitor

Track command workload.

Example:

``` text
COMMANDS

GET          4,812/s
SET          2,182/s
HGET           921/s
EXPIRE         811/s
ZRANGE         212/s
EVAL            31/s
```

## Metrics

-   Total calls
-   Calls/sec
-   Errors
-   Latency
-   Command frequency
-   Workload percentage

Use command statistics rather than continuously running `MONITOR` in
production unless explicitly requested, because `MONITOR` can add
overhead.

------------------------------------------------------------------------

# 11. Client Monitor

Display connected clients.

Example:

``` text
CLIENTS

IP              Name       DB    Age     Idle
10.0.0.21       Laravel    0     42m     2s
10.0.0.22       Worker     0     18m     0s
10.0.0.30       API        1     2h      31s
```

## Client information

-   Client IP
-   Client name
-   Connection age
-   Idle time
-   Database
-   Flags
-   Input buffer
-   Output buffer
-   Client state
-   Connection count

Detect unusual conditions such as excessive idle connections or large
client buffers.

------------------------------------------------------------------------

# 12. Pub/Sub Monitor

For Redis Pub/Sub:

``` text
PUB/SUB

Channels

notifications       18 subscribers
events               42 subscribers
queue:updates         3 subscribers
```

## Features

-   Channel list
-   Subscriber count
-   Message rate
-   Pattern subscriptions
-   Channel inspection

------------------------------------------------------------------------

# 13. Redis Streams Manager

For Redis Streams:

``` text
STREAMS

orders
Length: 1,842,921

Consumer Groups

payment-worker
├── Consumers: 8
├── Pending: 42
└── Lag: 3
```

## Features

-   Stream inspection
-   Entry browsing
-   Consumer groups
-   Consumer inspection
-   Pending entries
-   Acknowledge messages
-   Stream trimming
-   Lag monitoring

Destructive operations require confirmation.

------------------------------------------------------------------------

# 14. Replication Monitor

Example:

``` text
REPLICATION

MASTER
10.0.0.10:6379

        |
        +-- [GREEN] Replica
        |      10.0.0.11
        |      Lag: 0.2s
        |
        +-- [RED] Replica
               10.0.0.12
               Lag: 18.4s
```

## Metrics

-   Redis role
-   Replica count
-   Replication offset
-   Replica lag
-   Sync status
-   Master link status
-   Replica priority
-   Replication errors

------------------------------------------------------------------------

# 15. Persistence Monitor

Support RDB and AOF monitoring.

## RDB

-   Last save
-   Last save duration
-   Changes since save
-   Background save status
-   RDB size
-   Save errors

## AOF

-   Enabled state
-   Current size
-   Rewrite status
-   Rewrite percentage
-   Rewrite duration
-   Pending fsync
-   AOF errors

Example:

``` text
PERSISTENCE

RDB             HEALTHY
Last Save       12 min ago
Save Duration   1.2s

AOF             HEALTHY
Rewrite         Idle
Size            1.8 GB
```

------------------------------------------------------------------------

# 16. Configuration Manager

Group Redis configuration into:

``` text
General
Memory
Network
Persistence
Security
Replication
Clients
Logging
Cluster
```

Example:

``` text
maxmemory              8gb
maxmemory-policy       allkeys-lru
timeout                0
tcp-keepalive          300
appendonly             yes
```

## Configuration features

-   View configuration
-   Search settings
-   Edit supported settings
-   Show current value
-   Show default value where known
-   Show whether restart is required
-   Record configuration changes

Dangerous configuration changes must require confirmation.

------------------------------------------------------------------------

# 17. Performance Advisor

The advisor should identify observable performance conditions and
provide recommendations.

Example:

``` text
REDIS PERFORMANCE ANALYSIS

[RED] Memory pressure       HIGH
[ORANGE] Large keys         17
[GREEN] Hit rate             98.1%
[ORANGE] Slow commands        3
[GREEN] Blocked clients       0
[GREEN] Network             NORMAL

Top areas to investigate:

1. Large keys
2. Slow commands
3. Memory fragmentation

[Inspect Large Keys]
[Inspect Slow Commands]
```

## Important rule

Recommendations must be presented as recommendations, not guaranteed
performance improvements.

Do not automatically modify production configuration or create/delete
keys based only on heuristic analysis.

------------------------------------------------------------------------

# 18. Alerts

## Built-in alert conditions

-   Memory \> 80%
-   Memory \> 90%
-   Hit rate below configured threshold
-   Connected clients above configured threshold
-   Evicted keys \> 0
-   Blocked clients \> 0
-   Replication lag \> configured threshold
-   Slowlog duration \> configured threshold
-   Fragmentation above configured threshold
-   Disk usage \> configured threshold
-   AOF rewrite failure
-   RDB save failure
-   Redis service stopped
-   Redis process unexpectedly terminated
-   New unexpected server exposure

## Notification channels

-   Email
-   Telegram
-   Webhook
-   Discord
-   Slack

Each alert should support:

-   Threshold
-   Severity
-   Cooldown
-   Enable/disable
-   Notification channel
-   Start/end time if scheduling is supported

------------------------------------------------------------------------

# 19. Audit Log

Every administrative action must be recorded.

Example:

``` text
2026-08-18 17:42

USER: admin

ACTION:
DELETE KEY

KEY:
session:8f91...

RESULT:
SUCCESS
```

## Audit events

-   Server added
-   Server removed
-   Key deleted
-   Key modified
-   Key renamed
-   TTL changed
-   Database flushed
-   Redis restarted
-   Redis shutdown
-   Configuration changed
-   ACL changed
-   Replication changed
-   Backup created
-   Restore performed
-   User permission changed

Audit records should include:

-   Timestamp
-   User
-   Server
-   Action
-   Target
-   Before state where appropriate
-   After state where appropriate
-   Result
-   Error message if failed
-   Request ID

------------------------------------------------------------------------

# 20. Security

## Authentication

Support:

-   Username/password
-   API tokens
-   Redis ACL
-   TLS
-   Certificate validation

Never store plaintext Redis passwords in application logs.

Secrets should be stored using a secure secret store or protected OS
credential mechanism.

## RBAC

Suggested roles:

### Viewer

-   View metrics
-   Browse keys
-   View slowlog
-   View clients
-   View configuration

### Operator

Viewer permissions plus:

-   Modify TTL
-   Manage non-destructive operational settings
-   Acknowledge alerts

### Admin

Operator permissions plus:

-   Delete keys
-   Modify configuration
-   Restart Redis
-   Manage persistence
-   Manage replication

### Super Admin

Admin permissions plus:

-   Manage users
-   Manage ACL
-   Manage server connections
-   Manage application security

------------------------------------------------------------------------

# 21. Backup and Restore

Support:

-   RDB backup
-   AOF backup
-   Configuration backup
-   Backup metadata

Example:

``` text
[Backup Now]

[Restore]

WARNING

Restore can replace the current dataset.

Confirmation:
Type RESTORE PRODUCTION
```

Restore operations must be protected by explicit confirmation and
authorization.

------------------------------------------------------------------------

# 22. Windows Host Integration

The Windows Agent should collect:

## Process metrics

-   Redis process CPU
-   Redis process memory
-   Handles
-   Threads
-   Process uptime
-   Executable path
-   Process ID

## Windows Service

-   Service name
-   Running/stopped state
-   Startup type
-   Service uptime
-   Service start/stop events

## System

-   CPU
-   RAM
-   Disk usage
-   Disk I/O
-   Network throughput
-   Windows Event Log

Architecture:

``` text
Redis Management
       |
       v
Redis Agent
       |
       +-- Redis metrics
       +-- Windows CPU
       +-- Windows RAM
       +-- Disk I/O
       +-- Network
       +-- Redis process
       +-- Windows Service
       +-- Event Log
```

------------------------------------------------------------------------

# 23. Historical Metrics

Store time-series metrics for analysis.

## Required views

-   Last 1 minute
-   Last 5 minutes
-   Last 1 hour
-   Last 24 hours
-   Last 7 days
-   Custom range

## Comparison

Support:

-   Today vs yesterday
-   This hour vs previous hour
-   This week vs previous week

Useful metrics:

-   Commands/sec
-   Memory
-   Clients
-   Hit rate
-   Evictions
-   Expirations
-   CPU
-   Network
-   Latency
-   Replication lag

------------------------------------------------------------------------

# 24. Key Performance Investigation Workflow

The main diagnostic workflow should be:

``` text
Detect
  |
  v
Explain
  |
  v
Recommend
  |
  v
User Approval
  |
  v
Apply
  |
  v
Verify
```

Example:

``` text
REDIS PERFORMANCE ISSUE

Query/command latency increased:
4.2 ms -> 18.7 ms

Potential contributors:

1. Large keys
2. Slow commands
3. Memory fragmentation

        |
        v

[Inspect Large Keys]
[Inspect Slow Commands]
[Inspect Memory]
```

After a user-approved change:

``` text
BEFORE
Average latency: 18.7 ms

AFTER
Average latency: 1.3 ms
```

The application must label this as an observed result rather than
claiming a guaranteed improvement.

------------------------------------------------------------------------

# 25. MVP Scope

The first release should contain:

1.  Server connection manager
2.  Real-time dashboard
3.  Key browser
4.  Key inspector
5.  TTL management
6.  Memory analyzer
7.  Slowlog
8.  Client monitor
9.  Configuration viewer
10. Audit log

## Phase 2

11. Performance Advisor
12. Alerts
13. Replication monitoring
14. RDB/AOF monitoring
15. Pub/Sub monitor
16. Redis Streams manager

## Phase 3

17. Redis Cluster
18. Redis Sentinel
19. Multi-server comparison
20. Anomaly detection
21. Backup/restore management
22. Advanced performance investigation

------------------------------------------------------------------------

# 26. Recommended Product Differentiator

The central feature should be:

> **"Why is Redis slow?"**

The user should not need to understand every Redis metric to diagnose a
problem.

Example:

``` text
REDIS PERFORMANCE ANALYSIS
──────────────────────────

[RED] Memory pressure       HIGH
[ORANGE] Large keys         17
[GREEN] Hit rate             98.1%
[ORANGE] Slow commands        3
[GREEN] Blocked clients       0
[GREEN] Network             NORMAL

Potential investigation areas:

1. Large keys
2. Slow commands
3. Memory fragmentation

[Inspect Large Keys]
[Inspect Slow Commands]
```

The tool should guide the operator from **symptom → evidence → possible
cause → recommended action → verification**.

------------------------------------------------------------------------

# 27. Design Principles

1.  **Read-only by default**
2.  **Destructive operations require confirmation**
3.  **Avoid expensive Redis operations on production**
4.  **Prefer incremental scanning over blocking key enumeration**
5.  **Never hide operational risk**
6.  **Record administrative actions**
7.  **Separate monitoring from enforcement**
8.  **Recommendations must be evidence-based**
9.  **Do not claim performance improvements before measuring them**
10. **Keep the monitoring agent lightweight**
11. **Protect Redis credentials**
12. **Support multiple Redis instances from the beginning**
