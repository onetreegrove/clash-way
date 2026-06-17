use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct FilterRule {
    pub include_keywords: Vec<String>,
    pub exclude_keywords: Vec<String>,
    pub rename_regex: String,
    pub rename_replace: String,
}

pub fn filter_nodes(
    nodes: Vec<serde_yaml::Value>,
    rule: &FilterRule,
) -> Result<Vec<serde_yaml::Value>, regex::Error> {
    let re = if !rule.rename_regex.is_empty() {
        Some(Regex::new(&rule.rename_regex)?)
    } else {
        None
    };

    let filtered = nodes
        .into_iter()
        .filter(|node| {
            let name = node.get("name").and_then(|v| v.as_str()).unwrap_or("");
            // 包含性检查
            let matches_include = rule.include_keywords.is_empty()
                || rule.include_keywords.iter().any(|k| name.contains(k));
            // 排除性检查
            let matches_exclude = !rule.exclude_keywords.is_empty()
                && rule.exclude_keywords.iter().any(|k| name.contains(k));
            matches_include && !matches_exclude
        })
        .map(|mut node| {
            if let Some(ref re) = re {
                if let Some(name_val) = node.get_mut("name") {
                    if let Some(name_str) = name_val.as_str() {
                        if let std::borrow::Cow::Owned(new_name) =
                            re.replace_all(name_str, &rule.rename_replace)
                        {
                            *name_val = serde_yaml::Value::String(new_name);
                        }
                    }
                }
            }
            node
        })
        .collect();
    Ok(filtered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_yaml::Value;

    fn make_node(name: &str) -> Value {
        let mut map = serde_yaml::Mapping::new();
        map.insert(
            Value::String("name".to_string()),
            Value::String(name.to_string()),
        );
        map.insert(
            Value::String("type".to_string()),
            Value::String("ss".to_string()),
        );
        Value::Mapping(map)
    }

    #[test]
    fn test_filter_nodes_include_exclude() {
        let nodes = vec![
            make_node("US-01-Premium"),
            make_node("US-02-Standard"),
            make_node("JP-01-Premium"),
            make_node("JP-02-Standard"),
            make_node("HK-01-Premium"),
        ];

        // Case 1: Filter to include "US" and exclude "Standard"
        let rule1 = FilterRule {
            include_keywords: vec!["US".to_string()],
            exclude_keywords: vec!["Standard".to_string()],
            rename_regex: r"^US-".to_string(),
            rename_replace: "United States ".to_string(),
        };

        let result1 = filter_nodes(nodes.clone(), &rule1).unwrap();
        assert_eq!(result1.len(), 1);
        assert_eq!(
            result1[0].get("name").unwrap().as_str().unwrap(),
            "United States 01-Premium"
        );

        // Case 2: Filter with empty keywords (should match all, only apply rename)
        let rule2 = FilterRule {
            include_keywords: vec![],
            exclude_keywords: vec!["Standard".to_string()],
            rename_regex: r"(\w{2})-\d{2}-(.*)".to_string(),
            rename_replace: "$1 - $2".to_string(),
        };

        let result2 = filter_nodes(nodes, &rule2).unwrap();
        assert_eq!(result2.len(), 3); // US-01-Premium, JP-01-Premium, HK-01-Premium
        assert_eq!(
            result2[0].get("name").unwrap().as_str().unwrap(),
            "US - Premium"
        );
        assert_eq!(
            result2[1].get("name").unwrap().as_str().unwrap(),
            "JP - Premium"
        );
        assert_eq!(
            result2[2].get("name").unwrap().as_str().unwrap(),
            "HK - Premium"
        );
    }

    #[test]
    fn test_filter_nodes_invalid_regex() {
        let nodes = vec![make_node("US-01-Premium")];
        let rule = FilterRule {
            include_keywords: vec![],
            exclude_keywords: vec![],
            rename_regex: r"*[invalid-regex".to_string(),
            rename_replace: "United States ".to_string(),
        };

        let result = filter_nodes(nodes, &rule);
        assert!(result.is_err());
    }

    #[test]
    fn test_filter_nodes_empty_regex() {
        let nodes = vec![make_node("US-01-Premium"), make_node("JP-01-Premium")];

        let rule = FilterRule {
            include_keywords: vec![],
            exclude_keywords: vec![],
            rename_regex: "".to_string(),
            rename_replace: "United States ".to_string(),
        };

        let result = filter_nodes(nodes, &rule).unwrap();
        assert_eq!(result.len(), 2);
        // Names should be unchanged because regex was empty
        assert_eq!(
            result[0].get("name").unwrap().as_str().unwrap(),
            "US-01-Premium"
        );
        assert_eq!(
            result[1].get("name").unwrap().as_str().unwrap(),
            "JP-01-Premium"
        );
    }
}
