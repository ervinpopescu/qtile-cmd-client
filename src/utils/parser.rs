use crate::utils::{
    graph::{ObjectType, OBJECTS},
    ipc::{Client, QtileError},
};
use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};
use serde_json::Number;
use serde_json::Value;
use std::{collections::HashMap, path::Path, str::FromStr};

/// Structured CLI compatibility error for `cmd-obj`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CmdObjError {
    InvalidObject {
        display: String,
        object_path: String,
    },
    MissingSelector {
        object_name: String,
    },
}

impl std::fmt::Display for CmdObjError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidObject { display, .. } => f.write_str(display),
            Self::MissingSelector { object_name } => {
                write!(
                    f,
                    "['{object_name}'] object needs a specified identifier e.g. '-o bar top'."
                )
            }
        }
    }
}

impl std::error::Error for CmdObjError {}

#[derive(PartialEq, Debug)]
pub(crate) enum NumberOrString {
    Uint(u32),
    String(String),
}

impl FromStr for NumberOrString {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.parse::<u32>() {
            Ok(n) => Ok(Self::Uint(n)),
            Err(_) => Ok(Self::String(s.to_string())),
        }
    }
}

/// Converts a CLI string argument to a JSON string so Qtile's `lift_args`
/// applies the target parameter's type annotation (matching `qtile cmd-obj`).
fn cli_arg_to_value(s: &str) -> Value {
    Value::String(s.to_owned())
}

/// Represents a parsed Qtile command ready for serialization as a JSON object (new IPC).
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct CommandParser {
    pub selectors: Vec<Vec<Value>>,
    #[serde(rename = "name")]
    pub command: String,
    pub args: Vec<Value>,
    pub kwargs: HashMap<String, Value>,
    pub lifted: bool,
}

/// The result of parsing parameters, either an executable command or help text.
pub enum CommandAction {
    Execute(CommandParser),
    Help(String),
}

impl CommandParser {
    /// Serializes the command as the JSON array format expected by Qtile's IPC handler:
    /// `[selectors, name, args, kwargs, lifted]`.
    ///
    /// Qtile's `interface.py:call()` positionally unpacks the incoming request as a tuple,
    /// so the payload must be a JSON array — not a JSON object.
    pub fn to_payload(&self) -> anyhow::Result<String> {
        let arr = serde_json::json!([
            self.selectors,
            self.command,
            self.args,
            self.kwargs,
            self.lifted
        ]);
        serde_json::to_string(&arr).context("Failed to serialize command payload")
    }

    /// Creates a [`CommandAction`] from raw CLI or library parameters.
    pub fn from_params(
        object: Option<Vec<String>>,
        function: Option<String>,
        args: Option<Vec<String>>,
        kwargs: Option<HashMap<String, Value>>,
        lifted: Option<bool>,
        info: bool,
    ) -> anyhow::Result<CommandAction> {
        Self::from_params_with_socket(object, function, args, kwargs, lifted, info, None)
    }

    /// Creates a [`CommandAction`] using an optional explicit IPC socket path.
    pub fn from_params_with_socket(
        object: Option<Vec<String>>,
        function: Option<String>,
        args: Option<Vec<String>>,
        kwargs: Option<HashMap<String, Value>>,
        lifted: Option<bool>,
        info: bool,
        socket: Option<&Path>,
    ) -> anyhow::Result<CommandAction> {
        let command: String;
        let mut args_to_be_sent: Vec<Value> = vec![];
        let kwargs: HashMap<String, Value> = kwargs.unwrap_or_default();
        let lifted = lifted.unwrap_or(true);

        let object_names = object.clone();
        let selectors = if let Some(v) = object {
            let joined = v.join(" ");
            Self::get_object(v).map_err(|e| {
                anyhow::Error::new(CmdObjError::InvalidObject {
                    display: e.to_string(),
                    object_path: joined,
                })
            })?
        } else {
            vec![]
        };

        match function {
            Some(ref s) => {
                if info {
                    let info_cmd = s.to_owned();
                    let info_text = format!(
                        "{}{}",
                        s,
                        Self::get_formatted_info_with_socket(
                            selectors.clone(),
                            &info_cmd,
                            true,
                            false,
                            socket,
                        )?
                    );
                    return Ok(CommandAction::Help(info_text));
                } else if s == "help" {
                    let help = Self::get_help_with_socket(&selectors, object_names, socket)?;
                    return Ok(CommandAction::Help(help));
                } else {
                    command = s.to_owned();
                }
            }
            None => {
                let help = Self::get_help_with_socket(&selectors, object_names, socket)?;
                return Ok(CommandAction::Help(help));
            }
        }

        if let Some(args) = args {
            args_to_be_sent = args.iter().map(|s| cli_arg_to_value(s)).collect();
        };

        Ok(CommandAction::Execute(Self {
            selectors,
            command,
            args: args_to_be_sent,
            kwargs,
            lifted,
        }))
    }

    /// Fetches the list of available commands and their docstrings in a single IPC call.
    pub fn get_help(
        selectors: &[Vec<Value>],
        object_names: Option<Vec<String>>,
    ) -> anyhow::Result<String> {
        Self::get_help_with_socket(selectors, object_names, None)
    }

    /// Fetches the list of available commands using an optional explicit IPC socket path.
    pub fn get_help_with_socket(
        selectors: &[Vec<Value>],
        object_names: Option<Vec<String>>,
        socket: Option<&Path>,
    ) -> anyhow::Result<String> {
        let expr = "__import__('json').dumps([[c, self.doc(c)] for c in self.commands()])";
        let eval_parser = CommandParser {
            selectors: selectors.to_owned(),
            command: "eval".to_string(),
            args: vec![Value::String(expr.to_string())],
            kwargs: HashMap::new(),
            lifted: true,
        };
        let data = eval_parser.to_payload()?;
        let response = Client::send_request_to(socket, data);
        let result = Client::match_response(response);

        match result {
            Ok(Value::String(json_str)) => {
                let entries: Vec<(String, String)> = serde_json::from_str(&json_str)
                    .context("failed to parse commands/docs JSON")?;
                let obj_string = object_names
                    .map(|v| v.join(" "))
                    .unwrap_or_else(|| "root".to_owned());
                let prefix = format!("-o {obj_string} -f ");
                Self::format_commands_help(&prefix, &entries)
            }
            Ok(_) => bail!("'eval' result should be a string"),
            Err(err) => {
                if let (Some(names), Some(qerr)) =
                    (object_names.as_deref(), err.downcast_ref::<QtileError>())
                {
                    if names.len() == 1 && qerr.code == 1 {
                        return Err(CmdObjError::MissingSelector {
                            object_name: names[0].clone(),
                        }
                        .into());
                    }
                }
                bail!("qtile error: {err}")
            }
        }
    }

    /// Splits a raw Qtile docstring into `(signature, description)`.
    fn split_docstring(doc: &str) -> anyhow::Result<(String, String)> {
        let mut lines = doc.splitn(3, '\n');
        let first = lines.next().unwrap_or("");
        let desc = lines.next().unwrap_or("").trim().to_string();

        let start = first.find('(').context("missing '(' in docstring")?;
        // Use rfind to find the *last* ')' so that signatures with nested
        // parentheses (e.g. default tuple values) are captured in full.
        let end = first.rfind(')').context("missing ')' in docstring")?;
        let sig = first[start..end + 1].to_string();
        Ok((sig, desc))
    }

    /// Formats a raw Qtile docstring into a readable help line.
    fn parse_docstring(doc: &str, include_args: bool, short: bool) -> anyhow::Result<String> {
        let (sig, desc) = Self::split_docstring(doc)?;
        let doc_args: &str = if !include_args {
            ""
        } else if short {
            if sig == "()" {
                " "
            } else {
                "*"
            }
        } else {
            &sig
        };
        Ok(format!("{doc_args} {desc}").trim_end().to_string())
    }

    /// Formats command/docstring pairs to match `qtile cmd-obj` output.
    fn format_commands_help(prefix: &str, entries: &[(String, String)]) -> anyhow::Result<String> {
        if entries.is_empty() {
            return Ok(String::new());
        }
        let mut output: Vec<(String, String)> = Vec::with_capacity(entries.len());
        for (cmd, doc_str) in entries {
            let doc_args = Self::parse_docstring(doc_str, true, true)?;
            output.push((format!("{prefix}{cmd}"), doc_args));
        }

        let max_cmd = output.iter().map(|(c, _)| c.len()).max().unwrap_or(0);
        let width = max_cmd + 1;
        let lines: Vec<String> = output
            .into_iter()
            .map(|(cmd, doc_args)| format!("{cmd:<width$}\t{doc_args}"))
            .collect();
        Ok(lines.join("\n"))
    }

    fn get_formatted_info_with_socket(
        selectors: Vec<Vec<Value>>,
        cmd: &str,
        args: bool,
        short: bool,
        socket: Option<&Path>,
    ) -> anyhow::Result<String> {
        let commands = CommandParser {
            selectors: selectors.clone(),
            command: "doc".to_string(),
            args: vec![Value::String(cmd.to_owned())],
            kwargs: HashMap::new(),
            lifted: true,
        };
        let data = commands.to_payload()?;
        let response = Client::send_request_to(socket, data);
        match Client::match_response(response) {
            Ok(res) => {
                let doc = res.as_str().context("doc result not a string")?;
                Self::parse_docstring(doc, args, short)
            }
            Err(err) => bail!("{err}"),
        }
    }

    /// Parses a list of object identifiers into Qtile selectors.
    ///
    /// The object path alternates between object names and optional selectors:
    /// `[name, selector, name, selector, ...]` or `[name, name, ...]`.
    ///
    /// This implementation uses an explicit index-based loop so the pairing
    /// logic is unambiguous and there are no hidden "skip" flags.
    fn get_object(mut object: Vec<String>) -> anyhow::Result<Vec<Vec<Value>>> {
        if object.first() == Some(&"root".to_owned()) {
            object.remove(0);
        };

        let mut selectors: Vec<Vec<Value>> = Vec::new();
        let mut i = 0;

        while i < object.len() {
            let name_str = &object[i];

            // A bare number at any position where an object name is expected is invalid.
            let name_parsed = name_str
                .parse::<NumberOrString>()
                .map_err(|e| anyhow::anyhow!(e))?;

            match name_parsed {
                NumberOrString::Uint(n) => {
                    bail!("Number {n} is not an object")
                }
                NumberOrString::String(name) => {
                    if !OBJECTS.contains(&name.as_str()) {
                        bail!("No such object \"{name}\"");
                    }

                    // Peek at the next token to see if it is a selector for this object.
                    let selector_value = if i + 1 < object.len() {
                        let next_str = &object[i + 1];
                        let next_parsed = next_str
                            .parse::<NumberOrString>()
                            .map_err(|e| anyhow::anyhow!(e))?;

                        match next_parsed {
                            NumberOrString::Uint(index) => {
                                // Attempt numeric index resolution first.
                                let obj_type = ObjectType::with_number(&name, index);
                                match obj_type {
                                    Ok(o) => {
                                        let idx = match o {
                                            ObjectType::Layout(idx)
                                            | ObjectType::Screen(idx)
                                            | ObjectType::Window(idx) => idx,
                                            _ => None,
                                        };
                                        i += 1; // consume the selector token
                                        idx.map(|n| Value::Number(Number::from(n)))
                                            .unwrap_or(Value::Null)
                                    }
                                    Err(_) => {
                                        // Fallback: some objects (e.g. group "1") accept numeric
                                        // strings as string selectors.
                                        if ObjectType::with_string(&name, index.to_string()).is_ok()
                                        {
                                            i += 1; // consume the selector token
                                            Value::String(index.to_string())
                                        } else {
                                            bail!("Object {name} does not take a numeric index");
                                        }
                                    }
                                }
                            }
                            NumberOrString::String(ref selector) => {
                                // Only consume the next token as a selector if the object
                                // accepts string selectors.  If it doesn't, treat the next
                                // token as the next object name (no selector for this one).
                                match ObjectType::with_string(&name, selector.clone()) {
                                    Ok(_) => {
                                        i += 1; // consume the selector token
                                        Value::String(selector.clone())
                                    }
                                    Err(_) => {
                                        // The next token is not a valid selector for this object.
                                        // Check whether it is a known object name (in which case
                                        // the current object just has no selector), or reject it.
                                        if OBJECTS.contains(&selector.as_str()) {
                                            // Next token is an object name — current object gets Null.
                                            Value::Null
                                        } else {
                                            bail!(
                                                "'{name}' does not accept a string selector (got '{selector}')"
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        // No following token — object without a selector.
                        Value::Null
                    };

                    selectors.push(vec![Value::String(name), selector_value]);
                }
            }

            i += 1;
        }

        Ok(selectors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_number_or_string_from_str() {
        assert_eq!(
            NumberOrString::from_str("123").unwrap(),
            NumberOrString::Uint(123)
        );
        assert_eq!(
            NumberOrString::from_str("abc").unwrap(),
            NumberOrString::String("abc".to_string())
        );
    }

    #[test]
    fn test_get_object_simple() {
        let obj = vec!["group".to_string()];
        let selectors = CommandParser::get_object(obj).unwrap();
        assert_eq!(
            selectors,
            vec![vec![Value::String("group".into()), Value::Null]]
        );
    }

    #[test]
    fn test_get_object_with_selector() {
        let obj = vec!["group".to_string(), "1".to_string()];
        let selectors = CommandParser::get_object(obj).unwrap();
        assert_eq!(
            selectors,
            vec![vec![
                Value::String("group".into()),
                Value::String("1".into())
            ]]
        );
    }

    #[test]
    fn test_get_object_with_index() {
        let obj = vec!["screen".to_string(), "0".to_string()];
        let selectors = CommandParser::get_object(obj).unwrap();
        assert_eq!(
            selectors,
            vec![vec![
                Value::String("screen".into()),
                Value::Number(0.into())
            ]]
        );
    }

    #[test]
    fn test_get_object_root() {
        let obj = vec!["root".to_string(), "layout".to_string()];
        let selectors = CommandParser::get_object(obj).unwrap();
        assert_eq!(
            selectors,
            vec![vec![Value::String("layout".into()), Value::Null]]
        );
    }

    #[test]
    fn test_get_object_invalid() {
        let obj = vec!["nonexistent".to_string()];
        assert!(CommandParser::get_object(obj).is_err());
    }

    #[test]
    fn test_get_object_complex_selector() {
        // Test bar with a string name that looks like a number
        let obj = vec!["bar".to_string(), "1".to_string()];
        let selectors = CommandParser::get_object(obj).unwrap();
        assert_eq!(
            selectors,
            vec![vec![Value::String("bar".into()), Value::String("1".into())]]
        );
    }

    #[test]
    fn test_get_object_multi_level() {
        let obj = vec![
            "group".to_string(),
            "1".to_string(),
            "window".to_string(),
            "123".to_string(),
        ];
        let selectors = CommandParser::get_object(obj).unwrap();
        assert_eq!(
            selectors,
            vec![
                vec![Value::String("group".into()), Value::String("1".into())],
                vec![Value::String("window".into()), Value::Number(123.into())],
            ]
        );
    }

    #[test]
    fn test_parse_docstring() {
        let doc = "cmd(arg1, arg2)\nThis is a test command.";
        let parsed = CommandParser::parse_docstring(doc, true, false).unwrap();
        assert_eq!(parsed, "(arg1, arg2) This is a test command.");

        let parsed_no_args = CommandParser::parse_docstring(doc, false, false).unwrap();
        assert_eq!(parsed_no_args, " This is a test command.");

        let parsed_short = CommandParser::parse_docstring(doc, true, true).unwrap();
        assert_eq!(parsed_short, "* This is a test command.");

        let empty_desc_no_args = CommandParser::parse_docstring("cmd()\n", true, true).unwrap();
        assert_eq!(empty_desc_no_args, "");
    }

    #[test]
    fn test_format_commands_help_matches_qtile() {
        let entries = vec![
            (
                "commands".to_string(),
                "commands()\nList commands".to_string(),
            ),
            ("doc".to_string(), "doc(name)\nShow doc".to_string()),
        ];
        let out = CommandParser::format_commands_help("-o core -f ", &entries).unwrap();
        assert_eq!(
            out,
            "-o core -f commands \t  List commands\n-o core -f doc      \t* Show doc"
        );
    }

    #[test]
    fn test_parse_docstring_nested_parens() {
        // Signature with a nested closing paren (default tuple value).
        // rfind(')') must capture the full signature, not truncate at the first ')'.
        let doc = "cmd(x: tuple = (0, 0))\nMove to position.";
        let parsed = CommandParser::parse_docstring(doc, true, false).unwrap();
        assert_eq!(parsed, "(x: tuple = (0, 0)) Move to position.");
    }

    #[test]
    fn test_parse_docstring_errors() {
        assert!(CommandParser::parse_docstring("no parens", true, false).is_err());
        assert!(CommandParser::parse_docstring("missing end (", true, false).is_err());
    }

    #[test]
    fn test_to_payload_is_array() {
        // Qtile's interface.py positionally unpacks the request, so we must send an array
        let parser = CommandParser {
            selectors: vec![vec![Value::String("group".into()), Value::Null]],
            command: "info".to_string(),
            args: vec![Value::String("arg1".to_string())],
            kwargs: HashMap::new(),
            lifted: true,
        };
        let payload = parser.to_payload().unwrap();
        let parsed: Value = serde_json::from_str(&payload).unwrap();
        // Must be [selectors, name, args, kwargs, lifted]
        let arr = parsed.as_array().expect("payload must be a JSON array");
        assert_eq!(arr.len(), 5);
        assert_eq!(arr[0], serde_json::json!([["group", null]])); // selectors
        assert_eq!(arr[1], Value::String("info".into())); // name
        assert_eq!(arr[2], serde_json::json!(["arg1"])); // args (string stays string)
        assert_eq!(arr[3], serde_json::json!({})); // kwargs
        assert_eq!(arr[4], Value::Bool(true)); // lifted
    }

    #[test]
    fn test_to_payload_numeric_args_typed() {
        // Numeric args supplied as strings must be sent as JSON numbers, not strings.
        let parser = CommandParser {
            selectors: vec![],
            command: "focus_by_index".to_string(),
            args: vec![Value::Number(2.into())],
            kwargs: HashMap::new(),
            lifted: true,
        };
        let payload = parser.to_payload().unwrap();
        let parsed: Value = serde_json::from_str(&payload).unwrap();
        let arr = parsed.as_array().expect("payload must be a JSON array");
        // args element must contain the number 2, not the string "2"
        assert_eq!(arr[2], serde_json::json!([2]));
    }

    #[test]
    fn test_cli_arg_to_value_preserves_strings() {
        assert_eq!(cli_arg_to_value("42"), Value::String("42".into()));
        assert_eq!(cli_arg_to_value("007"), Value::String("007".into()));
        assert_eq!(cli_arg_to_value("-5"), Value::String("-5".into()));
        assert_eq!(cli_arg_to_value("hello"), Value::String("hello".into()));
        assert_eq!(
            cli_arg_to_value("/path/to/file"),
            Value::String("/path/to/file".into())
        );
    }

    #[test]
    fn test_get_object_errors() {
        // Number at start
        assert!(CommandParser::get_object(vec!["1".into()]).is_err());
        // Unknown object name
        assert!(CommandParser::get_object(vec!["unknown".into()]).is_err());
        // Object that doesn't take index
        assert!(CommandParser::get_object(vec!["core".into(), "1".into()]).is_err());
    }

    #[test]
    fn test_get_object_rejects_string_selector_for_numeric_only_objects() {
        // screen, layout, window only accept numeric selectors — string must be rejected
        let err = CommandParser::get_object(vec!["screen".into(), "o".into()]).unwrap_err();
        assert!(
            err.to_string()
                .contains("does not accept a string selector"),
            "expected rejection message, got: {err}"
        );

        let err2 = CommandParser::get_object(vec!["layout".into(), "bad".into()]).unwrap_err();
        assert!(err2
            .to_string()
            .contains("does not accept a string selector"));

        let err3 = CommandParser::get_object(vec!["window".into(), "title".into()]).unwrap_err();
        assert!(err3
            .to_string()
            .contains("does not accept a string selector"));
    }

    #[test]
    #[ignore = "requires live Qtile socket"]
    fn test_command_parser_from_params() {
        // Execute action
        let action = CommandParser::from_params(
            Some(vec!["group".into()]),
            Some("info".into()),
            None,
            None,
            None,
            false,
        )
        .unwrap();
        if let CommandAction::Execute(p) = action {
            assert_eq!(p.command, "info");
            assert_eq!(p.selectors.len(), 1);
        } else {
            panic!("Expected Execute action");
        }

        // Help action (no function provided)
        let action_no_func =
            CommandParser::from_params(None, None, None, None, None, false).unwrap();
        assert!(matches!(action_no_func, CommandAction::Help(_)));

        // `-f help` matches `qtile cmd-obj` by listing available commands
        let action_help =
            CommandParser::from_params(None, Some("help".into()), None, None, None, false).unwrap();
        assert!(matches!(action_help, CommandAction::Help(_)));

        // Info action
        let action_info =
            CommandParser::from_params(None, Some("status".into()), None, None, None, true)
                .unwrap();
        assert!(matches!(action_info, CommandAction::Help(_)));
    }

    #[test]
    #[ignore = "requires live Qtile socket"]
    fn test_command_parser_get_help() {
        // In the coverage env, qtile is running, so this should succeed.
        let res = CommandParser::get_help(&[], None);
        assert!(res.is_ok());
    }

    fn with_mock_socket(response: &str) -> (std::path::PathBuf, std::thread::JoinHandle<String>) {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixListener;

        let dir = std::env::temp_dir().join(format!(
            "qticc-parser-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sock_path = dir.join("test.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        let reply = response.to_string();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req = String::new();
            stream.read_to_string(&mut req).unwrap();
            stream.write_all(reply.as_bytes()).unwrap();
            req
        });
        (sock_path, handle)
    }

    #[test]
    fn test_cmd_obj_error_display() {
        let invalid = CmdObjError::InvalidObject {
            display: "unknown obj".into(),
            object_path: "nope".into(),
        };
        assert_eq!(invalid.to_string(), "unknown obj");

        let missing = CmdObjError::MissingSelector {
            object_name: "bar".into(),
        };
        assert_eq!(
            missing.to_string(),
            "['bar'] object needs a specified identifier e.g. '-o bar top'."
        );
    }

    #[test]
    fn test_from_params_invalid_object() {
        let err = CommandParser::from_params(
            Some(vec!["nonexistent".into()]),
            Some("info".into()),
            None,
            None,
            None,
            false,
        )
        .err()
        .expect("expected InvalidObject error");
        let cmd_err = err.downcast_ref::<CmdObjError>().unwrap();
        assert!(matches!(
            cmd_err,
            CmdObjError::InvalidObject { object_path, .. } if object_path == "nonexistent"
        ));
    }

    #[test]
    fn test_from_params_with_socket_info_help_and_args() {
        // info=true fetches docstring via `doc`
        let (sock, handle) = with_mock_socket(r#"[0, "status(verbose)\nShow status"]"#);
        let action = CommandParser::from_params_with_socket(
            None,
            Some("status".into()),
            None,
            None,
            None,
            true,
            Some(&sock),
        )
        .unwrap();
        let req = handle.join().unwrap();
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());
        assert!(req.contains("\"doc\""));
        match action {
            CommandAction::Help(text) => assert_eq!(text, "status(verbose) Show status"),
            CommandAction::Execute(_) => panic!("expected Help"),
        }

        // info=true rejects non-string doc result
        let (sock, handle) = with_mock_socket("[0, 42]");
        let err = CommandParser::from_params_with_socket(
            None,
            Some("status".into()),
            None,
            None,
            None,
            true,
            Some(&sock),
        )
        .err()
        .unwrap();
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());
        assert!(err.to_string().contains("doc result not a string"));

        // info=true surfaces qtile error
        let (sock, handle) = with_mock_socket(r#"[1, "no doc"]"#);
        let err = CommandParser::from_params_with_socket(
            None,
            Some("status".into()),
            None,
            None,
            None,
            true,
            Some(&sock),
        )
        .err()
        .unwrap();
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());
        assert!(err.to_string().contains("no doc"));

        // `-f help` returns formatted help from single eval call
        let (sock, handle) = with_mock_socket(
            r#"[0, "[[\"commands\", \"commands()\\nList\"], [\"doc\", \"doc(n)\\nDoc\"]]"]"#,
        );
        let action = CommandParser::from_params_with_socket(
            None,
            Some("help".into()),
            None,
            None,
            None,
            false,
            Some(&sock),
        )
        .unwrap();
        let req = handle.join().unwrap();
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());
        assert!(req.contains("\"eval\""));
        match action {
            CommandAction::Help(text) => {
                assert_eq!(
                    text,
                    "-o root -f commands \t  List\n-o root -f doc      \t* Doc"
                );
            }
            CommandAction::Execute(_) => panic!("expected Help"),
        }

        // No `-f` with empty command list returns empty help string
        let (sock, handle) = with_mock_socket(r#"[0, "[]"]"#);
        let action = CommandParser::from_params_with_socket(
            None,
            None,
            None,
            None,
            None,
            false,
            Some(&sock),
        )
        .unwrap();
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());
        match action {
            CommandAction::Help(text) => assert_eq!(text, ""),
            CommandAction::Execute(_) => panic!("expected Help"),
        }

        // Execute preserves CLI args as strings
        let action = CommandParser::from_params_with_socket(
            None,
            Some("go".into()),
            Some(vec!["007".into(), "42".into()]),
            None,
            None,
            false,
            None,
        )
        .unwrap();
        match action {
            CommandAction::Execute(p) => {
                assert_eq!(
                    p.args,
                    vec![Value::String("007".into()), Value::String("42".into())]
                );
            }
            CommandAction::Help(_) => panic!("expected Execute"),
        }
    }

    #[test]
    fn test_get_help_with_socket_errors() {
        // Invalid JSON from eval
        let (sock, handle) = with_mock_socket(r#"[0, "{bad"]"#);
        let err = CommandParser::get_help_with_socket(&[], None, Some(&sock)).unwrap_err();
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());
        assert!(err
            .to_string()
            .contains("failed to parse commands/docs JSON"));

        // Non-string eval result
        let (sock, handle) = with_mock_socket("[0, 123]");
        let err = CommandParser::get_help_with_socket(&[], None, Some(&sock)).unwrap_err();
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());
        assert!(err.to_string().contains("'eval' result should be a string"));

        // Code 1 with single object name maps to MissingSelector
        let (sock, handle) = with_mock_socket(r#"[1, "missing selector"]"#);
        let err = CommandParser::get_help_with_socket(&[], Some(vec!["bar".into()]), Some(&sock))
            .unwrap_err();
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());
        assert_eq!(
            err.downcast_ref::<CmdObjError>(),
            Some(&CmdObjError::MissingSelector {
                object_name: "bar".into()
            })
        );

        // Other qtile error wraps message
        let (sock, handle) = with_mock_socket(r#"[2, "boom"]"#);
        let err = CommandParser::get_help_with_socket(&[], Some(vec!["bar".into()]), Some(&sock))
            .unwrap_err();
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());
        assert!(err.to_string().contains("qtile error:"));
    }
}
