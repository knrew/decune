use std::{collections::BTreeMap, env, path::PathBuf};

use anyhow::{Result, anyhow};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct SensitiveEnvMap {
    entries: BTreeMap<String, SensitiveEnvValue>,
}

impl SensitiveEnvMap {
    pub(crate) fn insert(&mut self, key: impl Into<String>, value: SensitiveEnvValue) {
        self.entries.insert(key.into(), value);
    }

    pub(crate) fn contains_key(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    pub(crate) fn get(&self, key: &str) -> Option<&SensitiveEnvValue> {
        self.entries.get(key)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&String, &SensitiveEnvValue)> {
        self.entries.iter()
    }

    pub(crate) fn redaction_values(&self) -> Vec<String> {
        self.entries
            .values()
            .flat_map(|value| value.redactions.iter().cloned())
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SensitiveEnvValue {
    pub(crate) value: String,
    pub(crate) redactions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExpandedEnvMap {
    pub(crate) values: BTreeMap<String, String>,
    pub(crate) sensitive: SensitiveEnvMap,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExpandedString {
    value: String,
    redactions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VariableContext {
    local_workspace_folder: PathBuf,
    local_workspace_folder_basename: String,
    container_workspace_folder: String,
    container_workspace_folder_basename: String,
    devcontainer_id: String,
    uid: u32,
    gid: u32,
    remote_user: String,
    remote_user_home: Option<String>,
    container_env: BTreeMap<String, String>,
    sensitive_container_env: SensitiveEnvMap,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VariableContextInput {
    pub(crate) local_workspace_folder: PathBuf,
    pub(crate) local_workspace_folder_basename: String,
    pub(crate) container_workspace_folder: String,
    pub(crate) container_workspace_folder_basename: String,
    pub(crate) devcontainer_id: String,
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    pub(crate) remote_user: String,
    pub(crate) remote_user_home: Option<String>,
}

impl VariableContext {
    pub(crate) fn new(input: VariableContextInput) -> Self {
        Self {
            local_workspace_folder: input.local_workspace_folder,
            local_workspace_folder_basename: input.local_workspace_folder_basename,
            container_workspace_folder: input.container_workspace_folder,
            container_workspace_folder_basename: input.container_workspace_folder_basename,
            devcontainer_id: input.devcontainer_id,
            uid: input.uid,
            gid: input.gid,
            remote_user: input.remote_user,
            remote_user_home: input.remote_user_home,
            container_env: BTreeMap::new(),
            sensitive_container_env: SensitiveEnvMap::default(),
        }
    }

    pub(crate) fn with_container_env(
        mut self,
        container_env: BTreeMap<String, String>,
        sensitive_container_env: &SensitiveEnvMap,
    ) -> Self {
        self.container_env = container_env;
        self.sensitive_container_env
            .clone_from(sensitive_container_env);
        self
    }
}

pub(crate) fn expand_variables(input: &str, context: &VariableContext) -> Result<String> {
    expand_variables_with(input, context, |name| match env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => Err(anyhow!(
            "Local environment variable is not valid Unicode: {name}"
        )),
    })
}

pub(crate) fn expand_remote_env_tracked(
    remote_env: &BTreeMap<String, String>,
    context: &VariableContext,
) -> Result<ExpandedEnvMap> {
    expand_env_map_tracked(remote_env, context)
}

pub(crate) fn expand_string_map_tracked(
    values: &BTreeMap<String, String>,
    context: &VariableContext,
) -> Result<ExpandedEnvMap> {
    expand_env_map_tracked(values, context)
}

pub(crate) fn expand_container_env_tracked(
    container_env: &BTreeMap<String, String>,
    context: &VariableContext,
) -> Result<ExpandedEnvMap> {
    reject_container_env_references(container_env)?;
    expand_env_map_tracked(container_env, context)
}

pub(crate) fn references_remote_user_variable(input: &str) -> Result<bool> {
    references_any_variable(input, &["remoteUser", "remoteUserHome"])
}

pub(crate) fn references_remote_user_home_variable(input: &str) -> Result<bool> {
    references_any_variable(input, &["remoteUserHome"])
}

pub(crate) fn references_any_variable(input: &str, names: &[&str]) -> Result<bool> {
    Ok(variable_expressions(input)?
        .into_iter()
        .any(|expression| names.contains(&expression)))
}

fn expand_env_map_tracked(
    values: &BTreeMap<String, String>,
    context: &VariableContext,
) -> Result<ExpandedEnvMap> {
    expand_env_map_tracked_with(values, context, |name| match env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => Err(anyhow!(
            "Local environment variable is not valid Unicode: {name}"
        )),
    })
}

fn expand_env_map_tracked_with<F>(
    values: &BTreeMap<String, String>,
    context: &VariableContext,
    mut local_env: F,
) -> Result<ExpandedEnvMap>
where
    F: FnMut(&str) -> Result<Option<String>>,
{
    let mut expanded = BTreeMap::new();
    let mut sensitive = SensitiveEnvMap::default();
    for (key, value) in values {
        let value =
            expand_variables_tracked_with(value, context, &mut local_env).map_err(|error| {
                error.context(format!("Failed to expand environment variable: {key}"))
            })?;
        if !value.redactions.is_empty() {
            let mut redactions = value.redactions;
            if !redactions.iter().any(|redaction| redaction == &value.value) {
                redactions.push(value.value.clone());
            }
            sensitive.insert(
                key.clone(),
                SensitiveEnvValue {
                    value: value.value.clone(),
                    redactions,
                },
            );
        }
        expanded.insert(key.clone(), value.value);
    }

    Ok(ExpandedEnvMap {
        values: expanded,
        sensitive,
    })
}

fn expand_variables_with<F>(
    input: &str,
    context: &VariableContext,
    mut local_env: F,
) -> Result<String>
where
    F: FnMut(&str) -> Result<Option<String>>,
{
    let mut output = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(start) = rest.find("${") {
        let split = split_variable_expression(input, rest, start)?;
        output.push_str(split.prefix);
        output.push_str(&resolve_expression(
            split.expression,
            context,
            &mut local_env,
        )?);
        rest = split.rest;
    }

    output.push_str(rest);
    Ok(output)
}

fn expand_variables_tracked_with<F>(
    input: &str,
    context: &VariableContext,
    mut local_env: F,
) -> Result<ExpandedString>
where
    F: FnMut(&str) -> Result<Option<String>>,
{
    let mut output = String::with_capacity(input.len());
    let mut redactions = Vec::new();
    let mut rest = input;

    while let Some(start) = rest.find("${") {
        let split = split_variable_expression(input, rest, start)?;
        output.push_str(split.prefix);
        let resolved = resolve_expression_tracked(split.expression, context, &mut local_env)?;
        output.push_str(&resolved.value);
        redactions.extend(resolved.redactions);
        rest = split.rest;
    }

    output.push_str(rest);
    Ok(ExpandedString {
        value: output,
        redactions,
    })
}

fn resolve_expression<F>(
    expression: &str,
    context: &VariableContext,
    local_env: &mut F,
) -> Result<String>
where
    F: FnMut(&str) -> Result<Option<String>>,
{
    if let Some(rest) = expression.strip_prefix("localEnv:") {
        return resolve_local_env(rest, local_env);
    }
    if let Some(rest) = expression.strip_prefix("containerEnv:") {
        return resolve_container_env(rest, context).map(|(_, value)| value);
    }

    match expression {
        "localWorkspaceFolder" => Ok(context
            .local_workspace_folder
            .to_string_lossy()
            .into_owned()),
        "localWorkspaceFolderBasename" => Ok(context.local_workspace_folder_basename.clone()),
        "containerWorkspaceFolder" => Ok(context.container_workspace_folder.clone()),
        "containerWorkspaceFolderBasename" => {
            Ok(context.container_workspace_folder_basename.clone())
        }
        "devcontainerId" => Ok(context.devcontainer_id.clone()),
        "uid" => Ok(context.uid.to_string()),
        "gid" => Ok(context.gid.to_string()),
        "remoteUser" => Ok(context.remote_user.clone()),
        "remoteUserHome" => context.remote_user_home.clone().ok_or_else(|| {
            anyhow!(
                "${{remoteUserHome}} is unavailable because the remote user has no passwd entry"
            )
        }),
        _ => Err(anyhow!("Unknown config variable: ${{{expression}}}")),
    }
}

fn resolve_expression_tracked<F>(
    expression: &str,
    context: &VariableContext,
    local_env: &mut F,
) -> Result<ExpandedString>
where
    F: FnMut(&str) -> Result<Option<String>>,
{
    if let Some(rest) = expression.strip_prefix("localEnv:") {
        return resolve_local_env_tracked(rest, local_env);
    }
    if let Some(rest) = expression.strip_prefix("containerEnv:") {
        return resolve_container_env_tracked(rest, context);
    }

    Ok(ExpandedString {
        value: resolve_expression(expression, context, local_env)?,
        redactions: Vec::new(),
    })
}

fn resolve_container_env<'a>(
    expression: &'a str,
    context: &VariableContext,
) -> Result<(&'a str, String)> {
    let (name, default) = split_env_expression(expression, "containerEnv")?;
    let value = context.container_env.get(name).map_or_else(
        || {
            default
                .map(str::to_owned)
                .ok_or_else(|| anyhow!("Container environment variable is not set: {name}"))
        },
        |value| Ok(value.clone()),
    )?;
    Ok((name, value))
}

fn resolve_container_env_tracked(
    expression: &str,
    context: &VariableContext,
) -> Result<ExpandedString> {
    let (name, value) = resolve_container_env(expression, context)?;
    let redactions = context
        .sensitive_container_env
        .get(name)
        .filter(|sensitive| sensitive.value == value)
        .map_or_else(Vec::new, |sensitive| sensitive.redactions.clone());

    Ok(ExpandedString { value, redactions })
}

fn resolve_local_env_tracked<F>(expression: &str, local_env: &mut F) -> Result<ExpandedString>
where
    F: FnMut(&str) -> Result<Option<String>>,
{
    let (name, default) = split_env_expression(expression, "localEnv")?;

    Ok(local_env(name)?.map_or_else(
        || ExpandedString {
            value: default.unwrap_or("").to_owned(),
            redactions: Vec::new(),
        },
        |value| ExpandedString {
            value: value.clone(),
            redactions: vec![value],
        },
    ))
}

fn resolve_local_env<F>(expression: &str, local_env: &mut F) -> Result<String>
where
    F: FnMut(&str) -> Result<Option<String>>,
{
    let (name, default) = split_env_expression(expression, "localEnv")?;

    Ok(local_env(name)?.unwrap_or_else(|| default.unwrap_or("").to_owned()))
}

fn split_env_expression<'a>(
    expression: &'a str,
    variable: &str,
) -> Result<(&'a str, Option<&'a str>)> {
    let (name, default) = expression
        .split_once(':')
        .map_or((expression, None), |(name, default)| (name, Some(default)));
    if name.is_empty() {
        return Err(anyhow!("{variable} variable name must not be empty"));
    }

    Ok((name, default))
}

fn reject_container_env_references(values: &BTreeMap<String, String>) -> Result<()> {
    for (key, value) in values {
        for expression in variable_expressions(value)? {
            if expression.starts_with("containerEnv:") {
                return Err(anyhow!(
                    "Container environment value must not reference containerEnv because it would create a circular environment dependency: {key}. Check devcontainer.json containerEnv and decune config [container_env]"
                ));
            }
        }
    }

    Ok(())
}

fn variable_expressions(input: &str) -> Result<Vec<&str>> {
    let mut expressions = Vec::new();
    let mut rest = input;

    while let Some(start) = rest.find("${") {
        let split = split_variable_expression(input, rest, start)?;
        expressions.push(split.expression);
        rest = split.rest;
    }

    Ok(expressions)
}

struct VariableExpressionSplit<'a> {
    prefix: &'a str,
    expression: &'a str,
    rest: &'a str,
}

fn split_variable_expression<'a>(
    input: &str,
    rest: &'a str,
    start: usize,
) -> Result<VariableExpressionSplit<'a>> {
    let (prefix, after_prefix) = rest.split_at(start);
    let Some(after_start) = after_prefix.strip_prefix("${") else {
        return Err(anyhow!(
            "Unclosed variable expression in config string: {input}"
        ));
    };
    let end = after_start
        .find('}')
        .ok_or_else(|| anyhow!("Unclosed variable expression in config string: {input}"))?;
    let (expression, after_expression) = after_start.split_at(end);
    let Some(next_rest) = after_expression.strip_prefix('}') else {
        return Err(anyhow!(
            "Unclosed variable expression in config string: {input}"
        ));
    };
    Ok(VariableExpressionSplit {
        prefix,
        expression,
        rest: next_rest,
    })
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, path::PathBuf};

    use proptest::prelude::*;

    use super::*;

    fn context() -> VariableContext {
        VariableContext::new(VariableContextInput {
            local_workspace_folder: PathBuf::from("/workspace/project"),
            local_workspace_folder_basename: "project".to_owned(),
            container_workspace_folder: "/workspaces/project".to_owned(),
            container_workspace_folder_basename: "project".to_owned(),
            devcontainer_id: "abc123def456".to_owned(),
            uid: 1000,
            gid: 1001,
            remote_user: "vscode".to_owned(),
            remote_user_home: Some("/home/vscode".to_owned()),
        })
    }

    fn expand_with_env(input: &str, values: &[(&str, &str)]) -> Result<String> {
        let values = values
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect::<BTreeMap<_, _>>();

        expand_variables_with(input, &context(), |name| Ok(values.get(name).cloned()))
    }

    fn context_with_container_env(values: &[(&str, &str)]) -> VariableContext {
        let sensitive = SensitiveEnvMap::default();
        context().with_container_env(
            values
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
            &sensitive,
        )
    }

    fn context_without_remote_user_home() -> VariableContext {
        VariableContext::new(VariableContextInput {
            local_workspace_folder: PathBuf::from("/workspace/project"),
            local_workspace_folder_basename: "project".to_owned(),
            container_workspace_folder: "/workspaces/project".to_owned(),
            container_workspace_folder_basename: "project".to_owned(),
            devcontainer_id: "abc123def456".to_owned(),
            uid: 1000,
            gid: 1001,
            remote_user: "1001:1001".to_owned(),
            remote_user_home: None,
        })
    }

    #[test]
    fn expands_supported_variables() {
        let expanded = expand_with_env(
            "${localWorkspaceFolder}:${localWorkspaceFolderBasename}:\
${containerWorkspaceFolder}:${containerWorkspaceFolderBasename}:\
${devcontainerId}:${uid}:${gid}:${remoteUser}:${remoteUserHome}",
            &[],
        )
        .unwrap();

        assert_eq!(
            expanded,
            "/workspace/project:project:/workspaces/project:project:abc123def456:1000:1001:vscode:/home/vscode"
        );
    }

    #[test]
    fn remote_user_home_errors_when_unavailable() {
        let context = context_without_remote_user_home();

        let remote_user = expand_variables_with("${remoteUser}", &context, |_| Ok(None)).unwrap();
        let error = expand_variables_with("${remoteUserHome}", &context, |_| Ok(None))
            .expect_err("remoteUserHome must require a resolved passwd home");

        assert_eq!(remote_user, "1001:1001");
        assert!(
            error
                .to_string()
                .contains("remote user has no passwd entry")
        );
    }

    #[test]
    fn expands_local_env_variable() {
        let expanded =
            expand_with_env("token-${localEnv:DECUNE_TOKEN}", &[("DECUNE_TOKEN", "abc")]).unwrap();

        assert_eq!(expanded, "token-abc");
    }

    #[test]
    fn tracked_env_marks_values_derived_from_local_env() {
        let values = BTreeMap::from([
            (
                "NPM_TOKEN".to_owned(),
                "prefix-${localEnv:NPM_TOKEN}".to_owned(),
            ),
            (
                "DEFAULTED".to_owned(),
                "${localEnv:DECUNE_MISSING:fallback}".to_owned(),
            ),
        ]);
        let local_env = BTreeMap::from([("NPM_TOKEN".to_owned(), "secret-token".to_owned())]);
        let expanded = expand_env_map_tracked_with(&values, &context(), |name| {
            Ok(local_env.get(name).cloned())
        })
        .unwrap();

        assert_eq!(
            expanded.values.get("NPM_TOKEN").map(String::as_str),
            Some("prefix-secret-token")
        );
        assert_eq!(
            expanded.sensitive.get("NPM_TOKEN").unwrap().redactions,
            vec!["secret-token".to_owned(), "prefix-secret-token".to_owned()]
        );
        assert!(!expanded.sensitive.contains_key("DEFAULTED"));
    }

    #[test]
    fn tracked_env_propagates_sensitive_container_env_redactions() {
        let mut sensitive = SensitiveEnvMap::default();
        sensitive.insert(
            "TOKEN",
            SensitiveEnvValue {
                value: "container-secret-token".to_owned(),
                redactions: vec![
                    "secret-token".to_owned(),
                    "container-secret-token".to_owned(),
                ],
            },
        );
        let context = context().with_container_env(
            BTreeMap::from([("TOKEN".to_owned(), "container-secret-token".to_owned())]),
            &sensitive,
        );
        let values = BTreeMap::from([(
            "TOKEN_COPY".to_owned(),
            "remote-${containerEnv:TOKEN}".to_owned(),
        )]);

        let expanded = expand_env_map_tracked_with(&values, &context, |_| Ok(None)).unwrap();

        assert_eq!(
            expanded.values.get("TOKEN_COPY").map(String::as_str),
            Some("remote-container-secret-token")
        );
        assert_eq!(
            expanded.sensitive.get("TOKEN_COPY").unwrap().redactions,
            vec![
                "secret-token".to_owned(),
                "container-secret-token".to_owned(),
                "remote-container-secret-token".to_owned(),
            ]
        );
    }

    #[test]
    fn tracked_env_does_not_propagate_stale_or_defaulted_container_env_redactions() {
        let mut sensitive = SensitiveEnvMap::default();
        sensitive.insert(
            "TOKEN",
            SensitiveEnvValue {
                value: "planned-secret".to_owned(),
                redactions: vec!["planned-secret".to_owned()],
            },
        );
        let context = context().with_container_env(
            BTreeMap::from([("TOKEN".to_owned(), "runtime-value".to_owned())]),
            &sensitive,
        );
        let values = BTreeMap::from([
            ("TOKEN_COPY".to_owned(), "${containerEnv:TOKEN}".to_owned()),
            (
                "DEFAULTED".to_owned(),
                "${containerEnv:MISSING:fallback:with:colon}".to_owned(),
            ),
        ]);

        let expanded = expand_env_map_tracked_with(&values, &context, |_| Ok(None)).unwrap();

        assert_eq!(
            expanded.values.get("TOKEN_COPY").map(String::as_str),
            Some("runtime-value")
        );
        assert_eq!(
            expanded.values.get("DEFAULTED").map(String::as_str),
            Some("fallback:with:colon")
        );
        assert!(!expanded.sensitive.contains_key("TOKEN_COPY"));
        assert!(!expanded.sensitive.contains_key("DEFAULTED"));
    }

    #[test]
    fn local_env_default_is_used_when_missing() {
        let expanded = expand_with_env("${localEnv:DECUNE_MISSING:fallback}", &[]).unwrap();

        assert_eq!(expanded, "fallback");
    }

    #[test]
    fn empty_local_env_value_takes_precedence_over_default() {
        let expression = "${localEnv:VAR:fallback}";
        assert_eq!(expand_with_env(expression, &[("VAR", "")]).unwrap(), "");

        let values = BTreeMap::from([("OPTIONAL".to_owned(), expression.to_owned())]);
        let expanded =
            expand_env_map_tracked_with(&values, &context(), |_| Ok(Some(String::new()))).unwrap();
        assert_eq!(expanded.values["OPTIONAL"], "");
    }

    #[test]
    fn local_env_default_may_contain_colons() {
        let expanded =
            expand_with_env("${localEnv:DECUNE_MISSING:fallback:with:colon}", &[]).unwrap();

        assert_eq!(expanded, "fallback:with:colon");
    }

    #[test]
    fn expands_container_env_variable() {
        let context = context_with_container_env(&[("PATH", "/usr/local/bin:/usr/bin")]);
        let expanded = expand_variables("${containerEnv:PATH}:/extra", &context).unwrap();

        assert_eq!(expanded, "/usr/local/bin:/usr/bin:/extra");
    }

    #[test]
    fn container_env_default_is_used_when_missing() {
        let context = context_with_container_env(&[]);
        let expanded =
            expand_variables("${containerEnv:MISSING:fallback:with:colon}", &context).unwrap();

        assert_eq!(expanded, "fallback:with:colon");
    }

    #[test]
    fn empty_container_env_value_takes_precedence_over_default() {
        let context = context_with_container_env(&[("VAR", "")]);
        let expanded = expand_variables("${containerEnv:VAR:fallback}", &context).unwrap();

        assert_eq!(expanded, "");
    }

    #[test]
    fn missing_container_env_accepts_an_empty_default() {
        let context = context_with_container_env(&[]);
        let expanded = expand_variables("${containerEnv:MISSING:}", &context).unwrap();

        assert_eq!(expanded, "");
    }

    #[test]
    fn missing_container_env_without_default_is_rejected() {
        let context = context_with_container_env(&[]);
        let error = expand_variables("${containerEnv:MISSING}", &context).unwrap_err();

        assert_eq!(
            error.to_string(),
            "Container environment variable is not set: MISSING"
        );
    }

    #[test]
    fn empty_container_env_name_is_rejected() {
        let error = expand_variables("${containerEnv:}", &context()).unwrap_err();

        assert_eq!(
            error.to_string(),
            "containerEnv variable name must not be empty"
        );
    }

    #[test]
    fn container_env_value_must_not_reference_container_env() {
        let values =
            BTreeMap::from([("PATH".to_owned(), "${containerEnv:PATH}:/extra".to_owned())]);
        let error = expand_container_env_tracked(&values, &context()).unwrap_err();

        let message = error.to_string();

        assert!(message.contains("must not reference containerEnv"));
        assert!(message.contains("devcontainer.json containerEnv"));
        assert!(message.contains("decune config [container_env]"));
    }

    #[test]
    fn empty_local_env_name_is_rejected() {
        let error = expand_with_env("${localEnv:}", &[]).unwrap_err();

        assert_eq!(
            error.to_string(),
            "localEnv variable name must not be empty"
        );
    }

    #[test]
    fn missing_local_env_expands_to_an_empty_string() {
        let expanded = expand_with_env("a${localEnv:DECUNE_MISSING}b", &[]).unwrap();

        assert_eq!(expanded, "ab");
    }

    #[test]
    fn tracked_env_uses_defaults_for_missing_local_env() {
        for (expression, expected) in [
            ("${localEnv:VAR}", ""),
            ("${localEnv:VAR:}", ""),
            ("${localEnv:VAR:fallback}", "fallback"),
        ] {
            let values = BTreeMap::from([("OPTIONAL".to_owned(), expression.to_owned())]);
            let expanded = expand_env_map_tracked_with(&values, &context(), |_| Ok(None)).unwrap();

            assert_eq!(expanded.values["OPTIONAL"], expected, "{expression}");
            assert!(!expanded.sensitive.contains_key("OPTIONAL"));
        }
    }

    #[test]
    fn unknown_variable_is_rejected() {
        let error = expand_with_env("${workspaceFolder}", &[]).unwrap_err();

        assert_eq!(
            error.to_string(),
            "Unknown config variable: ${workspaceFolder}"
        );
    }

    #[test]
    fn unclosed_variable_is_rejected() {
        let error = expand_with_env("${remoteUser", &[]).unwrap_err();

        assert!(
            error
                .to_string()
                .contains("Unclosed variable expression in config string")
        );
    }

    proptest! {
        #[test]
        fn strings_without_variable_opening_are_unchanged(input in "[^$]{0,128}") {
            prop_assert_eq!(expand_with_env(&input, &[]).unwrap(), input);
        }
    }
}
