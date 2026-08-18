//! Parsers for Redis text protocol payloads (`INFO`, `CLIENT LIST`, replication).

use super::model::*;
use std::collections::BTreeMap;

/// Parses `INFO all` output. Section headers (`# Memory`) are dropped except for
/// `Keyspace`, `Commandstats` and `Latencystats`, which use their own layout.
pub fn parse_info(raw: &str) -> InfoSnapshot {
    let mut snap = InfoSnapshot { raw: raw.to_string(), ..Default::default() };
    let mut section = String::new();
    let mut fields: BTreeMap<String, String> = BTreeMap::new();

    for line in raw.lines() {
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix('#') {
            section = name.trim().to_ascii_lowercase();
            continue;
        }
        let Some((key, value)) = line.split_once(':') else { continue };
        match section.as_str() {
            "keyspace" => {
                if let Some(db) = parse_keyspace_line(key, value) {
                    snap.keyspace.push(db);
                }
            }
            "commandstats" => {
                if let Some(stat) = parse_commandstat_line(key, value) {
                    snap.commandstats.push(stat);
                }
            }
            "latencystats" => {
                if let Some(cmd) = key.strip_prefix("latency_percentiles_usec_")
                    && let Some(p50) = field_of(value, "p50") {
                        snap.latencystats.insert(cmd.to_string(), p50);
                    }
            }
            _ => {
                fields.insert(key.to_string(), value.to_string());
            }
        }
    }

    snap.keyspace.sort_by_key(|db| db.index);
    snap.fields = fields;
    snap
}

/// `db0:keys=1,expires=0,avg_ttl=0`
fn parse_keyspace_line(key: &str, value: &str) -> Option<KeyspaceDb> {
    let index = key.strip_prefix("db")?.parse::<i64>().ok()?;
    Some(KeyspaceDb {
        index,
        keys: field_of(value, "keys").unwrap_or(0.0) as u64,
        expires: field_of(value, "expires").unwrap_or(0.0) as u64,
        avg_ttl_ms: field_of(value, "avg_ttl").unwrap_or(0.0) as u64,
    })
}

/// `cmdstat_get:calls=10,usec=50,usec_per_call=5.00,rejected_calls=0,failed_calls=0`
fn parse_commandstat_line(key: &str, value: &str) -> Option<CommandStat> {
    let command = key.strip_prefix("cmdstat_")?.to_string();
    Some(CommandStat {
        command,
        calls: field_of(value, "calls").unwrap_or(0.0) as u64,
        usec: field_of(value, "usec").unwrap_or(0.0) as u64,
        usec_per_call: field_of(value, "usec_per_call").unwrap_or(0.0),
        rejected: field_of(value, "rejected_calls").unwrap_or(0.0) as u64,
        failed: field_of(value, "failed_calls").unwrap_or(0.0) as u64,
        rate: 0.0,
        share: 0.0,
    })
}

/// Extracts `name=<number>` from a comma-separated Redis field list.
fn field_of(text: &str, name: &str) -> Option<f64> {
    text.split(',')
        .filter_map(|part| part.split_once('='))
        .find(|(k, _)| k.trim() == name)
        .and_then(|(_, v)| v.trim().parse::<f64>().ok())
}

/// Extracts `name=<text>` from a space-separated Redis field list.
fn word_of<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.split_whitespace()
        .filter_map(|part| part.split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

/// Parses `CLIENT LIST` output, one client per line.
pub fn parse_client_list(raw: &str) -> Vec<ClientInfo> {
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let num = |name: &str| word_of(line, name).and_then(|v| v.parse::<i64>().ok());
            ClientInfo {
                id: num("id").unwrap_or(0),
                addr: word_of(line, "addr").unwrap_or("").to_string(),
                name: word_of(line, "name").unwrap_or("").to_string(),
                db: num("db").unwrap_or(0),
                age_secs: num("age").unwrap_or(0),
                idle_secs: num("idle").unwrap_or(0),
                flags: word_of(line, "flags").unwrap_or("").to_string(),
                cmd: word_of(line, "cmd").unwrap_or("").to_string(),
                input_buffer: num("qbuf").unwrap_or(0),
                output_buffer: num("omem").unwrap_or(0),
                sub: num("sub").unwrap_or(0),
                psub: num("psub").unwrap_or(0),
                multi: num("multi").unwrap_or(-1),
                resp: word_of(line, "resp").unwrap_or("").to_string(),
            }
        })
        .collect()
}

/// Reads the `slaveN:ip=...,port=...,state=...,offset=...,lag=...` lines of INFO.
pub fn parse_replicas(info: &InfoSnapshot) -> Vec<ReplicaInfo> {
    let mut replicas = Vec::new();
    for index in 0..1024 {
        let Some(line) = info.get(&format!("slave{index}")) else { break };
        replicas.push(ReplicaInfo {
            ip: line
                .split(',')
                .filter_map(|p| p.split_once('='))
                .find(|(k, _)| *k == "ip")
                .map(|(_, v)| v.to_string())
                .unwrap_or_default(),
            port: field_of(line, "port").unwrap_or(0.0) as u16,
            state: line
                .split(',')
                .filter_map(|p| p.split_once('='))
                .find(|(k, _)| *k == "state")
                .map(|(_, v)| v.to_string())
                .unwrap_or_default(),
            offset: field_of(line, "offset").unwrap_or(0.0) as i64,
            lag_secs: field_of(line, "lag").unwrap_or(0.0) as i64,
        });
    }
    replicas
}

/// Longest common prefix bucket for a key, cut at `depth` separators.
/// `cache:product:991` at depth 2 becomes `cache:product:*`.
pub fn prefix_of(key: &str, depth: usize) -> String {
    // A key with no separator is its own bucket.
    if !key.contains(':') {
        return key.to_string();
    }
    let parts: Vec<&str> = key.split(':').take(depth.max(1)).collect();
    format!("{}:*", parts.join(":"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_info_sections() {
        let raw = "# Server\r\nredis_version:7.2.4\r\n\r\n# Keyspace\r\ndb0:keys=12,expires=3,avg_ttl=100\r\n# Commandstats\r\ncmdstat_get:calls=5,usec=25,usec_per_call=5.00,rejected_calls=0,failed_calls=0\r\n";
        let info = parse_info(raw);
        assert_eq!(info.text("redis_version"), "7.2.4");
        assert_eq!(info.keyspace[0].keys, 12);
        assert_eq!(info.keyspace[0].expires, 3);
        assert_eq!(info.commandstats[0].command, "get");
        assert_eq!(info.commandstats[0].calls, 5);
    }

    #[test]
    fn hit_rate_needs_lookups() {
        let mut info = parse_info("# Stats\r\nkeyspace_hits:0\r\nkeyspace_misses:0\r\n");
        assert!(info.hit_rate().is_none());
        info.fields.insert("keyspace_hits".into(), "98".into());
        info.fields.insert("keyspace_misses".into(), "2".into());
        assert!((info.hit_rate().unwrap() - 0.98).abs() < 1e-9);
    }

    #[test]
    fn parses_client_line() {
        let raw = "id=7 addr=10.0.0.21:52344 name=Laravel age=2520 idle=2 flags=N db=0 sub=0 psub=0 multi=-1 qbuf=26 omem=0 cmd=client|list resp=2";
        let clients = parse_client_list(raw);
        assert_eq!(clients.len(), 1);
        assert_eq!(clients[0].ip(), "10.0.0.21");
        assert_eq!(clients[0].name, "Laravel");
        assert_eq!(clients[0].age_secs, 2520);
        assert_eq!(clients[0].cmd, "client|list");
    }

    #[test]
    fn prefix_buckets() {
        assert_eq!(prefix_of("cache:product:991", 2), "cache:product:*");
        assert_eq!(prefix_of("user:1001", 1), "user:*");
        assert_eq!(prefix_of("standalone", 2), "standalone");
    }
}
