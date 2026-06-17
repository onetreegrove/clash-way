pub mod filter;
pub mod parser;

use filter::{filter_nodes, FilterRule};
use std::error::Error;

pub fn parse_and_filter(raw_yaml: &str, rule: &FilterRule) -> Result<String, Box<dyn Error>> {
    let mut yaml_value: serde_yaml::Value = serde_yaml::from_str(raw_yaml)?;
    if let serde_yaml::Value::Mapping(ref mut map) = yaml_value {
        if let Some(proxies_val) = map.get_mut("proxies") {
            let original_val = std::mem::replace(proxies_val, serde_yaml::Value::Null);
            if let serde_yaml::Value::Sequence(proxies_seq) = original_val {
                let filtered = filter_nodes(proxies_seq, rule)?;
                *proxies_val = serde_yaml::Value::Sequence(filtered);
            } else {
                *proxies_val = original_val;
            }
        }
    }
    let output = serde_yaml::to_string(&yaml_value)?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_and_filter_integration() {
        let raw_yaml = r#"
port: 7890
socks-port: 7891
allow-lan: true
mode: rule
log-level: info
proxies:
  - name: "US-01-Premium"
    type: ss
    server: us1.example.com
    port: 443
    cipher: aes-256-gcm
    password: pass
  - name: "JP-01-Premium"
    type: ss
    server: jp1.example.com
    port: 443
    cipher: aes-256-gcm
    password: pass
  - name: "US-02-Standard"
    type: ss
    server: us2.example.com
    port: 443
    cipher: aes-256-gcm
    password: pass
rules:
  - MATCH,DIRECT
"#;

        let rule = FilterRule {
            include_keywords: vec!["US".to_string()],
            exclude_keywords: vec!["Standard".to_string()],
            rename_regex: r"^US-".to_string(),
            rename_replace: "United States - ".to_string(),
        };

        let result_yaml = parse_and_filter(raw_yaml, &rule).unwrap();

        // Parse back to verify values
        let parsed: serde_yaml::Value = serde_yaml::from_str(&result_yaml).unwrap();

        // Verify other configuration keys are preserved
        assert_eq!(parsed.get("port").unwrap().as_i64().unwrap(), 7890);
        assert_eq!(parsed.get("socks-port").unwrap().as_i64().unwrap(), 7891);
        assert_eq!(parsed.get("allow-lan").unwrap().as_bool().unwrap(), true);
        assert_eq!(parsed.get("mode").unwrap().as_str().unwrap(), "rule");
        assert_eq!(parsed.get("log-level").unwrap().as_str().unwrap(), "info");

        // Verify proxies are filtered and renamed
        let proxies = parsed.get("proxies").unwrap().as_sequence().unwrap();
        assert_eq!(proxies.len(), 1);
        assert_eq!(
            proxies[0].get("name").unwrap().as_str().unwrap(),
            "United States - 01-Premium"
        );

        // Verify rules are preserved
        let rules = parsed.get("rules").unwrap().as_sequence().unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].as_str().unwrap(), "MATCH,DIRECT");
    }
}
