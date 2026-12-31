//! Attached commands never share the offline command fallback.
use super::{ipc, parse_args, project, project::Project};
use serde_json::{Value, json};
use std::{io, path::Path};

fn invalid() -> io::Error {
    io::Error::other("expected a Studio command with valid arguments or a JSON object")
}

fn number(s: &str) -> io::Result<Value> {
    let n: Value = serde_json::from_str(s)?;
    if n.is_number() { Ok(n) } else { Err(invalid()) }
}

// Preserve numeric wire values and defer unit conversion to the active manifest.
fn sweep_value(raw: &str) -> Value {
    number(raw).unwrap_or_else(|_| json!(raw))
}

pub fn parse(args: &[String]) -> io::Result<Value> {
    if let [raw] = args
        && raw.trim_start().starts_with('{')
    {
        let value: Value = serde_json::from_str(raw)?;
        return value["op"].is_string().then_some(value).ok_or_else(invalid);
    }
    let args = parse_args(args)?;
    let op = args.words.first().ok_or_else(invalid)?;
    let mut cmd = json!({"op":op});
    match args.words.as_slice() {
        ["seek", at] => {
            if let Ok(t) = at.parse::<f64>() {
                cmd["ms"] = json!(t * 1000.);
            } else {
                cmd = json!({"op":"cue","phase":at});
            }
        }
        ["retime", phase, ms] => cmd = json!({"op":"retime","phase":phase,"ms":number(ms)?}),
        ["chrome", phase, mode] => cmd = json!({"op":"chrome","phase":phase,"mode":mode}),
        ["cue", phase] => cmd["phase"] = json!(phase),
        ["set", key, raw] => {
            cmd["key"] = json!(key);
            cmd["value"] = json!(raw);
        }
        ["reset" | "get", key] => cmd["key"] = json!(key),
        ["speed" | "loop" | "monitor" | "nativeTurns", v] => {
            cmd["value"] = serde_json::from_str(v)?;
        }
        ["step", v] => cmd["frames"] = number(v)?,
        ["scene", id] => cmd = json!({"op":"assign","type":"shader","source":id}),
        ["transition", effect] => cmd = json!({"op":"assign","effect":effect}),
        ["capture" | "viewport" | "save" | "open" | "export", path] => cmd["path"] = json!(path),
        ["import", kind, path] => cmd = json!({"op":"import","path":path,"type":kind}),
        ["compare", a, b] => cmd = json!({"op":"compare","before":a,"after":b}),
        ["sweep", key, range] => {
            let (min, max) = range.split_once("..").ok_or_else(invalid)?;
            cmd = json!({"op":"sweep","key":key,"min":sweep_value(min),"max":sweep_value(max)});
        }
        [_] => {}
        _ => return Err(invalid()),
    }
    for (flag, v) in args.flags {
        let key = flag.trim_start_matches("--").replace('-', "_");
        cmd[&key] = match key.as_str() {
            "step" if *op == "sweep" => sweep_value(v),
            "revision" | "duration_ms" | "delay_ms" | "step" | "ms" | "warmup" | "frames"
            | "heads" | "width" | "height" | "hz" | "point" | "index" => number(v)?,
            "phase" | "easing" | "source" | "type" | "effect" | "key" | "file" | "path" | "a"
            | "b" => json!(v),
            _ => return Err(invalid()),
        };
    }
    Ok(cmd)
}

pub fn run(args: &[String]) -> io::Result<()> {
    match args {
        [op, rest @ ..] if op == "open" => {
            let path = match rest {
                [] => None,
                [p] => Some(Path::new(p)),
                _ => return Err(invalid()),
            };
            super::app::open(path)
        }
        [op] if op == "list" => {
            println!("{}", ipc::list().map_err(io::Error::other)?["targets"]);
            Ok(())
        }
        [op, target, rest @ ..] if op == "attach" => {
            let cmd = parse(rest)?;
            if cmd["op"] == "watch" {
                return ipc::subscribe(target).map_err(io::Error::other);
            }
            let reply = ipc::attach(target, cmd).map_err(io::Error::other)?;
            println!("{reply}");
            if let Some(message) = reply["error"].as_str() {
                return Err(io::Error::other(message.to_owned()));
            }
            Ok(())
        }
        [op, ..] if matches!(op.as_str(), "list" | "attach") => Err(invalid()),
        _ => {
            println!("{}", serde_json::to_string_pretty(&super::execute(args)?)?);
            Ok(())
        }
    }
}

pub fn describe(path: &Path) -> io::Result<Value> {
    let project = Project::open(Some(path))?;
    let draft = &project.draft;
    let id = draft["phases"][0]["source"].as_str().ok_or_else(invalid)?;
    project::describe(draft, id)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn commands_never_fall_through_to_offline_writes() -> io::Result<()> {
        let command = |s: &str| parse(&s.split_whitespace().map(str::to_owned).collect::<Vec<_>>());
        assert_eq!(command("seek 8.125")?, json!({"op":"seek","ms":8125.}));
        assert_eq!(command("seek lock")?, json!({"op":"cue","phase":"lock"}));
        assert_eq!(
            command("set tiltMax 8deg --phase lock --delay-ms 10 --revision 3")?,
            json!({"op":"set","key":"tiltMax","value":"8deg","phase":"lock","delay_ms":10,"revision":3})
        );
        assert!(command("set x 1 --draft foo").is_err());
        assert!(run(&["attach".into()]).is_err());
        assert!(run(&["attach".into(), "status".into()]).is_err());
        Ok(())
    }
}
