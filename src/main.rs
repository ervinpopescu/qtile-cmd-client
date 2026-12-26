use std::collections::HashMap;

use clap::Parser;
use qtile_client_lib::utils;
use serde_json::Value;
#[cfg(feature = "repl")]
use utils::repl::Repl;
use utils::{
    args::{Args, Commands},
    client::{CallResult, CommandQuery, QtileClient},
    ipc::QtileError,
    parser::CmdObjError,
};

fn main() {
    let args = Args::parse();
    if let Err(err) = run(args) {
        if !err.is::<PrintedError>() {
            eprintln!("Error: {err:?}");
        }
        std::process::exit(1);
    }
}

fn parse_kwargs(raw: &[String]) -> anyhow::Result<HashMap<String, Value>> {
    let mut map = HashMap::with_capacity(raw.len());
    for pair in raw {
        let (k, v) = pair.split_once('=').unwrap_or(("", ""));
        if k.is_empty() || v.is_empty() {
            anyhow::bail!("{pair} is not a valid key=value pair.");
        }
        map.insert(k.to_string(), Value::String(v.to_string()));
    }
    Ok(map)
}

fn py_repr_str(s: &str) -> String {
    if s.contains('\'') && !s.contains('"') {
        format!("\"{}\"", s.replace('\\', "\\\\"))
    } else {
        format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}

/// Formats a JSON string with Python's `ensure_ascii=True` escaping.
fn write_json_ascii_str(out: &mut String, s: &str) {
    let encoded = serde_json::to_string(s).expect("serializing str to JSON never fails");
    for ch in encoded.chars() {
        if ch.is_ascii() {
            out.push(ch);
        } else {
            let mut buf = [0u16; 2];
            for unit in ch.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
}

/// Formats a `serde_json::Value` to match Python `json.dumps(val, indent=2)`.
fn format_python_json(val: &Value, indent: usize, out: &mut String) {
    match val {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => write_json_ascii_str(out, s),
        Value::Array(arr) => {
            if arr.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push_str("[\n");
            for (i, item) in arr.iter().enumerate() {
                for _ in 0..(indent + 2) {
                    out.push(' ');
                }
                format_python_json(item, indent + 2, out);
                if i + 1 < arr.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            for _ in 0..indent {
                out.push(' ');
            }
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{\n");
            for (i, (k, v)) in map.iter().enumerate() {
                for _ in 0..(indent + 2) {
                    out.push(' ');
                }
                write_json_ascii_str(out, k);
                out.push_str(": ");
                format_python_json(v, indent + 2, out);
                if i + 1 < map.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            for _ in 0..indent {
                out.push(' ');
            }
            out.push('}');
        }
    }
}

fn format_cmd_obj_stdout_error(
    err: &anyhow::Error,
    funcname: Option<&str>,
    cli_args: &[String],
) -> Option<String> {
    if let Some(cmd_err) = err.downcast_ref::<CmdObjError>() {
        return Some(match cmd_err {
            CmdObjError::InvalidObject { object_path, .. } => {
                format!("Specified object does not exist: {object_path}")
            }
            CmdObjError::MissingSelector { object_name } => {
                format!("['{object_name}'] object needs a specified identifier e.g. '-o bar top'.")
            }
        });
    }
    if let Some(qerr) = err.downcast_ref::<QtileError>() {
        let f = funcname?;
        return match qerr.code {
            1 if qerr.message == "No such command" => {
                Some(format!("error: Sorry no function  {f}"))
            }
            1 => Some(format!(
                "error: Command '{f}' returned error: {}",
                qerr.message
            )),
            2 => {
                let py_args = cli_args
                    .iter()
                    .map(|a| py_repr_str(a))
                    .collect::<Vec<_>>()
                    .join(", ");
                Some(format!(
                    "error: Sorry cannot run function '{f}' with arguments [{py_args}]: {}",
                    qerr.message
                ))
            }
            _ => None,
        };
    }
    None
}

pub(crate) fn run(args: Args) -> anyhow::Result<()> {
    let client = QtileClient::new();

    match args.command {
        Commands::CmdObj {
            object,
            function,
            args,
            kwargs,
            info,
            socket,
            json,
        } => {
            let cli_args = args.clone().unwrap_or_default();
            let func_for_err = function.clone();
            let mut query = CommandQuery::new().info(info);
            if let Some(o) = object {
                query = query.object(o);
            }
            if let Some(f) = function {
                query = query.function(f);
            }
            if let Some(a) = args {
                query = query.args(a);
            }
            if let Some(k) = kwargs {
                query = query.kwargs(parse_kwargs(&k)?);
            }

            let res = client.call_with_socket(query, socket.as_deref());
            match res {
                Ok(result) => {
                    if json {
                        println!("{}", serde_json::to_string(&result.to_json())?);
                    } else {
                        match result {
                            CallResult::Value(Value::Null) => {}
                            CallResult::Value(v) => {
                                let mut out = String::new();
                                format_python_json(&v, 0, &mut out);
                                println!("{out}");
                            }
                            CallResult::Text(t) => println!("{t}"),
                        }
                    }
                    Ok(())
                }
                Err(err) => {
                    if let Some(msg) =
                        format_cmd_obj_stdout_error(&err, func_for_err.as_deref(), &cli_args)
                    {
                        println!("{msg}");
                        // Keep returning Err so unit tests still observe failure; main exits 1.
                        Err(PrintedError.into())
                    } else {
                        Err(err)
                    }
                }
            }
        }
        #[cfg(feature = "repl")]
        Commands::Repl => {
            let mut repl = Repl::new();
            repl.run()
        }
    }
}

#[derive(Debug)]
struct PrintedError;

impl std::fmt::Display for PrintedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("command failed")
    }
}

impl std::error::Error for PrintedError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::args::Commands;
    use serde_json::json;

    #[test]
    fn test_run_cmd_obj_status() {
        let args = Args {
            command: Commands::CmdObj {
                object: None,
                function: Some("status".to_string()),
                args: None,
                kwargs: None,
                info: false,
                socket: None,
                json: true,
            },
        };
        let res = run(args);
        if let Err(err) = res {
            println!(
                "Warning: test_run_cmd_obj_status failed, likely no qtile socket: {:?}",
                err
            );
        }
    }

    #[test]
    fn test_run_invalid_object() {
        let args = Args {
            command: Commands::CmdObj {
                object: Some(vec!["nonexistent".to_string()]),
                function: Some("info".to_string()),
                args: None,
                kwargs: None,
                info: false,
                socket: None,
                json: false,
            },
        };
        assert!(run(args).is_err());
    }

    #[test]
    fn test_run_invalid_function() {
        let args = Args {
            command: Commands::CmdObj {
                object: None,
                function: Some("nonexistent_func".to_string()),
                args: None,
                kwargs: None,
                info: false,
                socket: None,
                json: false,
            },
        };
        assert!(run(args).is_err());
    }

    #[test]
    #[cfg(feature = "repl")]
    fn test_run_repl_init() {
        let _repl = Repl::new();
    }

    #[test]
    #[allow(irrefutable_let_patterns)]
    fn test_args_defaults() {
        let args = Args::try_parse_from(["qticc", "cmd-obj"]).unwrap();
        if let Commands::CmdObj { function, .. } = args.command {
            assert_eq!(function, None);
        } else {
            panic!("Expected CmdObj default");
        }
    }

    #[test]
    fn test_parse_kwargs() {
        let kw = parse_kwargs(&["name=group".into(), "x=1=2".into()]).unwrap();
        assert_eq!(kw.get("name"), Some(&json!("group")));
        assert_eq!(kw.get("x"), Some(&json!("1=2")));
        assert!(parse_kwargs(&["bad".into()]).is_err());
        assert!(parse_kwargs(&["=val".into()]).is_err());
        assert!(parse_kwargs(&["key=".into()]).is_err());
    }

    #[test]
    fn test_format_python_json_ascii_and_order() {
        let v: Value = serde_json::from_str(r#"{"z": "café 日本語", "a": []}"#).unwrap();
        let mut out = String::new();
        format_python_json(&v, 0, &mut out);
        assert_eq!(
            out,
            "{\n  \"z\": \"caf\\u00e9 \\u65e5\\u672c\\u8a9e\",\n  \"a\": []\n}"
        );
    }
}
