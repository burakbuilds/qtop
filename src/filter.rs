use crate::format::parse_size_bytes;
use crate::model::ProcessInfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Gt,
    Ge,
    Lt,
    Le,
    Eq,
}

impl CmpOp {
    fn eval_f64(self, lhs: f64, rhs: f64) -> bool {
        match self {
            Self::Gt => lhs > rhs,
            Self::Ge => lhs >= rhs,
            Self::Lt => lhs < rhs,
            Self::Le => lhs <= rhs,
            Self::Eq => (lhs - rhs).abs() < 0.05,
        }
    }

    fn eval_u64(self, lhs: u64, rhs: u64) -> bool {
        match self {
            Self::Gt => lhs > rhs,
            Self::Ge => lhs >= rhs,
            Self::Lt => lhs < rhs,
            Self::Le => lhs <= rhs,
            Self::Eq => lhs == rhs,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum FilterTerm {
    Text(String),
    Not(Box<FilterTerm>),
    Cpu(CmpOp, f64),
    Mem(CmpOp, u64),
    Disk(CmpOp, f64),
    Port(Option<u16>),
    User(String),
    Pid(u32),
    Group(String),
    State(String),
}

#[derive(Debug, Clone, Default)]
pub struct FilterQuery {
    pub terms: Vec<FilterTerm>,
    /// Malformed filters must not select an unrelated process.
    pub error: Option<String>,
}

impl FilterQuery {
    pub fn parse(input: &str) -> Self {
        let mut query = Self::default();
        for tok in input.split_whitespace() {
            match parse_token(tok) {
                Ok(term) => query.terms.push(term),
                Err(needs) => {
                    query
                        .error
                        .get_or_insert_with(|| format!("{tok} needs {needs}"));
                }
            }
        }
        query
    }

    pub fn wants_ports(&self) -> bool {
        self.terms.iter().any(|term| match term {
            FilterTerm::Not(inner) => matches!(**inner, FilterTerm::Port(_)),
            term => matches!(term, FilterTerm::Port(_)),
        })
    }

    pub fn matches_group(&self, p: &ProcessInfo, name: &str) -> bool {
        fn matches(term: &FilterTerm, p: &ProcessInfo, name: &str) -> bool {
            match term {
                FilterTerm::Not(inner) => !matches(inner, p, name),
                FilterTerm::Text(q) | FilterTerm::Group(q) => {
                    contains_ci(name, q) || match_term(term, p)
                }
                _ => match_term(term, p),
            }
        }
        self.error.is_none() && self.terms.iter().all(|term| matches(term, p, name))
    }

    pub fn matches(&self, p: &ProcessInfo) -> bool {
        self.error.is_none() && self.terms.iter().all(|term| match_term(term, p))
    }
}

/// Split `cpu>=5` into its operator and value. Returns None when no operator follows the key.
fn comparison<'a>(tok: &'a str, keys: &[&str]) -> Option<(CmpOp, &'a str)> {
    let rest = keys.iter().find_map(|key| tok.strip_prefix(key))?;
    [
        (">=", CmpOp::Ge),
        ("<=", CmpOp::Le),
        (">", CmpOp::Gt),
        ("<", CmpOp::Lt),
        ("=", CmpOp::Eq),
        (":", CmpOp::Eq),
    ]
    .into_iter()
    .find_map(|(sign, op)| Some((op, rest.strip_prefix(sign)?)))
}

fn parse_token(tok: &str) -> Result<FilterTerm, &'static str> {
    let lower = tok.to_ascii_lowercase();
    match lower.strip_prefix(['-', '!']) {
        Some(rest) if !rest.is_empty() => Ok(FilterTerm::Not(Box::new(parse_term(rest)?))),
        _ => parse_term(&lower),
    }
}

fn parse_term(tok: &str) -> Result<FilterTerm, &'static str> {
    if let Some((op, value)) = comparison(tok, &["cpu"]) {
        return match value.strip_suffix('%').unwrap_or(value).parse::<f64>() {
            Ok(v) if (0.0..=100.0).contains(&v) => Ok(FilterTerm::Cpu(op, v)),
            _ => Err("a percentage from 0 to 100, such as cpu>5"),
        };
    }
    if let Some((op, value)) = comparison(tok, &["mem", "ram"]) {
        return parse_size_bytes(value)
            .map(|bytes| FilterTerm::Mem(op, bytes))
            .ok_or("a size, such as mem>200m");
    }
    if let Some((op, value)) = comparison(tok, &["disk", "io"]) {
        return parse_size_bytes(value)
            .map(|bytes| FilterTerm::Disk(op, bytes as f64))
            .ok_or("a size, such as disk>1m");
    }

    let Some((key, value)) = tok.split_once(':') else {
        return Ok(FilterTerm::Text(tok.to_string()));
    };
    let text = |term: fn(String) -> FilterTerm| match value {
        "" => Err("a value after the colon"),
        _ => Ok(term(value.to_string())),
    };
    match key {
        "port" if matches!(value, "" | "*" | "any") => Ok(FilterTerm::Port(None)),
        "port" => match value.parse() {
            Ok(port) => Ok(FilterTerm::Port(Some(port))),
            Err(_) => Err("a port number or *"),
        },
        "has" if matches!(value, "port" | "ports") => Ok(FilterTerm::Port(None)),
        "pid" => match value.parse() {
            Ok(pid) => Ok(FilterTerm::Pid(pid)),
            Err(_) => Err("a process ID"),
        },
        "user" | "u" => text(FilterTerm::User),
        "group" | "app" => text(FilterTerm::Group),
        "state" | "s" => text(FilterTerm::State),
        _ => Ok(FilterTerm::Text(tok.to_string())),
    }
}

fn contains_ci(haystack: &str, needle_lower: &str) -> bool {
    haystack.to_ascii_lowercase().contains(needle_lower)
}

fn match_text_fields(p: &ProcessInfo, needle_lower: &str) -> bool {
    contains_ci(&p.name, needle_lower)
        || contains_ci(&p.group, needle_lower)
        || contains_ci(&p.cmd_summary, needle_lower)
        || contains_ci(&p.cmdline, needle_lower)
        || contains_ci(&p.user, needle_lower)
        || p.pid.to_string().contains(needle_lower)
}

fn match_term(term: &FilterTerm, p: &ProcessInfo) -> bool {
    match term {
        FilterTerm::Text(q) => match_text_fields(p, q),
        FilterTerm::Not(inner) => !match_term(inner, p),
        // Unknown usage never satisfies a threshold.
        FilterTerm::Cpu(op, v) => !p.restricted && op.eval_f64(p.cpu_pct as f64, *v),
        FilterTerm::Mem(op, v) => !p.restricted && op.eval_u64(p.mem_bytes, *v),
        FilterTerm::Disk(op, v) => {
            !p.restricted && op.eval_f64(p.disk_read_bps + p.disk_write_bps, *v)
        }
        FilterTerm::Port(None) => !p.ports.is_empty(),
        FilterTerm::Port(Some(port)) => p.ports.iter().any(|pi| pi.port == *port),
        FilterTerm::User(u) => contains_ci(&p.user, u),
        FilterTerm::Pid(pid) => p.pid == *pid,
        FilterTerm::Group(g) => contains_ci(&p.group, g),
        FilterTerm::State(s) => {
            p.state.as_str().starts_with(s.as_str())
                || p.state.short().to_ascii_lowercase().starts_with(s.as_str())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{PortInfo, PortProto, ProcessState, ProcessText};
    use std::sync::Arc;

    fn sample_proc() -> ProcessInfo {
        ProcessInfo {
            pid: 4242,
            start_id: 0,
            restricted: false,
            ppid: 1,
            uid: 501,
            text: Arc::new(ProcessText {
                user: "alice".to_string(),
                name: "node".to_string(),
                group: "node".to_string(),
                exe_path: "/opt/homebrew/bin/node".to_string(),
                cmdline: "node next dev -p 3000".to_string(),
                cmd_summary: "node next dev".to_string(),
            }),
            state: ProcessState::Running,
            cpu_pct: 14.5,
            mem_bytes: 600 * 1024 * 1024,
            mem_is_footprint: true,
            rss_bytes: 550 * 1024 * 1024,
            disk_read_bps: 2048.0,
            disk_write_bps: 0.0,
            threads: 10,
            start_time_secs: 0,
            cpu_time_secs: 12.0,
            ports: vec![PortInfo {
                port: 3000,
                proto: PortProto::Tcp,
                local_addr: "127.0.0.1".to_string(),
            }],
            is_mine: true,
            owner: None,
        }
    }

    #[test]
    fn test_structured_filter() {
        let p = sample_proc();
        assert!(FilterQuery::parse("node cpu>10 mem>500m port:3000 user:alice -chrome").matches(&p));
        assert!(!FilterQuery::parse("cpu>20").matches(&p));
        assert!(!FilterQuery::parse("mem>1g").matches(&p));
        assert!(!FilterQuery::parse("-node").matches(&p));
        assert!(FilterQuery::parse("state:run port:*").matches(&p));
        assert!(!FilterQuery::parse("port:8080").matches(&p));
    }

    #[test]
    fn every_field_can_be_excluded() {
        let p = sample_proc();
        for matching in ["user:alice", "cpu>10", "mem>500m", "port:3000", "pid:4242", "state:run"] {
            assert!(FilterQuery::parse(matching).matches(&p), "{matching}");
            assert!(!FilterQuery::parse(&format!("-{matching}")).matches(&p), "-{matching}");
            assert!(!FilterQuery::parse(&format!("!{matching}")).matches(&p), "!{matching}");
        }
        assert!(FilterQuery::parse("-user:root -port:22").matches(&p));
        assert!(FilterQuery::parse("-port:22").wants_ports());
        // Only the first dash negates, so command-line flags can be excluded as text.
        assert!(FilterQuery::parse("--type=gpu").matches(&p));
    }

    #[test]
    fn malformed_fields_are_reported_instead_of_searched_as_text() {
        for bad in ["mem>2x", "cpu>", "cpu>nan", "-disk>fast", "port:70000", "pid:me", "user:"] {
            let error = FilterQuery::parse(&format!("node {bad}")).error;
            assert!(error.is_some_and(|e| e.starts_with(bad)), "{bad}");
        }
        for text in ["node", "iostat", "memcached", "next:dev", "-chrome", "c:\\tools"] {
            assert_eq!(FilterQuery::parse(text).error, None, "{text}");
        }
    }

    #[test]
    fn invalid_filters_cannot_select_processes() {
        let p = sample_proc();
        for bad in [
            "node port:65536",
            "cpu>5%%",
            "cpu<-1",
            "cpu>101",
            "mem>1e300t",
        ] {
            let query = FilterQuery::parse(bad);
            assert!(query.error.is_some(), "{bad}");
            assert!(!query.matches(&p), "{bad}");
        }
        assert!(FilterQuery::parse("cpu>=0% cpu<=100%").matches(&p));
    }

    #[test]
    fn unknown_usage_never_meets_a_threshold() {
        let mut p = sample_proc();
        p.restricted = true;
        for query in ["cpu<50", "mem>1m", "disk<1g"] {
            assert!(!FilterQuery::parse(query).matches(&p), "{query}");
        }
        assert!(FilterQuery::parse("user:alice").matches(&p));
    }
}
