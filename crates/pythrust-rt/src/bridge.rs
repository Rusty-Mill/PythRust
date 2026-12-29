//! The client of the Python bridge's helper (M6e-3, D253): a `python3`
//! subprocess running the fixed script `bridge.py`.
//!
//! Each request and reply is a frame: a `u32` length, then a body. A
//! request is an op byte (`I` import, `G` attribute, `M` method, `F`
//! stubbed function, `S` str or repr, `R` release, which has no reply)
//! and its operands. A reply is a status (`k` value, `e` Python raised,
//! `m` the value does not cross), the text Python printed while it ran,
//! and the value or message. Numbers are little-endian; a string or
//! bytes is its `u32` length and itself.

use std::io::{Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

const SCRIPT: &str = include_str!("bridge.py");

/// A value crossing either way (D244).
#[derive(Debug, Clone, PartialEq)]
pub enum Wire {
    None,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Bytes(Vec<u8>),
    List(Vec<Wire>),
    Dict(Vec<(Wire, Wire)>),
    /// An object kept in the helper, with its Python type's name.
    Handle(u64, String),
}

/// One request that has a reply.
#[derive(Debug)]
pub enum Request<'a> {
    Import(&'a str),
    Attr(u64, &'a str),
    /// As `Attr`, but the result is kept in the helper whatever it is,
    /// so that it can be called.
    Bind(u64, &'a str),
    Method(u64, &'a str, &'a [Wire]),
    /// A stubbed function, by its module and name, kept to be called.
    Function(&'a str, &'a str),
    /// A call of that function: the description of the result it must
    /// give, and its arguments.
    Call(u64, &'a str, &'a [Wire]),
    /// `str(x)`, or `repr(x)` when set.
    Show(u64, bool),
}

/// How a request ended.
#[derive(Debug, PartialEq)]
pub enum Reply {
    Value(Wire),
    /// Python raised: its last traceback line.
    Raised(String),
    /// The result does not cross as the type wanted: what it was.
    Mismatch(String),
}

/// A running helper.
pub struct Bridge {
    child: Child,
    input: Option<ChildStdin>,
    output: ChildStdout,
}

impl Bridge {
    /// Spawns the helper for a program in `dir`, where it finds modules
    /// first, as `python` finds them beside a script. `argv` is what the
    /// program's own `sys.argv` holds, which Python's holds too.
    pub fn start(dir: &str, argv: &[String]) -> Result<Bridge, String> {
        let mut child = spawn("python3", dir, argv)
            // Python's Windows installer names it `python` only.
            .or_else(|e| match cfg!(windows) {
                true => spawn("python", dir, argv),
                false => Err(e),
            })
            .map_err(|e| format!("a Python import needs `python3`: cannot run it: {e}"))?;
        let (input, output) = (child.stdin.take(), child.stdout.take());
        let (Some(input), Some(output)) = (input, output) else {
            return Err("cannot talk to the Python helper".to_string());
        };
        Ok(Bridge {
            child,
            input: Some(input),
            output,
        })
    }

    /// Sends `request` and waits for its reply; what Python printed
    /// meanwhile comes first.
    pub fn ask(&mut self, request: &Request<'_>) -> Result<(Vec<u8>, Reply), String> {
        self.send(&encode(request))?;
        let mut length = [0; 4];
        self.receive(&mut length)?;
        let mut body = vec![0; u32::from_le_bytes(length) as usize];
        self.receive(&mut body)?;
        decode(&body).ok_or_else(|| "the Python helper sent a malformed reply".to_string())
    }

    /// Lets the helper forget the object `handle`.
    pub fn release(&mut self, handle: u64) -> Result<(), String> {
        let mut body = vec![b'R'];
        body.extend(handle.to_le_bytes());
        self.send(&body)
    }

    fn send(&mut self, body: &[u8]) -> Result<(), String> {
        let stopped = |e| format!("the Python helper stopped: {e}");
        let Some(input) = &mut self.input else {
            return Err("the Python helper is closed".to_string());
        };
        let length = u32::try_from(body.len())
            .map_err(|_| "a value too large to pass to Python".to_string())?;
        input.write_all(&length.to_le_bytes()).map_err(stopped)?;
        input.write_all(body).map_err(stopped)?;
        input.flush().map_err(stopped)
    }

    fn receive(&mut self, into: &mut [u8]) -> Result<(), String> {
        self.output
            .read_exact(into)
            .map_err(|e| format!("the Python helper stopped: {e}"))
    }
}

impl Drop for Bridge {
    /// Closing its input ends the helper; waiting reaps it.
    fn drop(&mut self) {
        drop(self.input.take());
        // Nothing can act on a failure to reap a child at exit.
        let _ = self.child.wait();
    }
}

fn spawn(python: &str, dir: &str, argv: &[String]) -> std::io::Result<Child> {
    Command::new(python)
        .args(["-B", "-c", SCRIPT, dir])
        .args(argv)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
}

fn encode(request: &Request<'_>) -> Vec<u8> {
    let mut out = Vec::new();
    match request {
        Request::Import(name) => {
            out.push(b'I');
            blob(&mut out, name.as_bytes());
        }
        Request::Attr(handle, name) => {
            out.push(b'G');
            out.extend(handle.to_le_bytes());
            blob(&mut out, name.as_bytes());
        }
        Request::Bind(handle, name) => {
            out.push(b'B');
            out.extend(handle.to_le_bytes());
            blob(&mut out, name.as_bytes());
        }
        Request::Method(handle, name, args) => {
            out.push(b'M');
            out.extend(handle.to_le_bytes());
            blob(&mut out, name.as_bytes());
            values(&mut out, args);
        }
        Request::Function(module, name) => {
            out.push(b'L');
            blob(&mut out, module.as_bytes());
            blob(&mut out, name.as_bytes());
        }
        Request::Call(handle, want, args) => {
            out.push(b'F');
            out.extend(handle.to_le_bytes());
            blob(&mut out, want.as_bytes());
            values(&mut out, args);
        }
        Request::Show(handle, repr) => {
            out.push(b'S');
            out.extend(handle.to_le_bytes());
            out.push(if *repr { b'r' } else { b's' });
        }
    }
    out
}

/// A length, which `send` has bounded by refusing a frame past `u32`.
fn count(out: &mut Vec<u8>, n: usize) {
    out.extend(u32::try_from(n).unwrap_or(u32::MAX).to_le_bytes());
}

fn blob(out: &mut Vec<u8>, data: &[u8]) {
    count(out, data.len());
    out.extend(data);
}

fn values(out: &mut Vec<u8>, all: &[Wire]) {
    count(out, all.len());
    for v in all {
        value(out, v);
    }
}

fn value(out: &mut Vec<u8>, v: &Wire) {
    match v {
        Wire::None => out.push(b'N'),
        Wire::Bool(b) => out.push(if *b { b'T' } else { b'F' }),
        Wire::Int(i) => {
            out.push(b'i');
            out.extend(i.to_le_bytes());
        }
        Wire::Float(f) => {
            out.push(b'f');
            out.extend(f.to_le_bytes());
        }
        Wire::Str(s) => {
            out.push(b's');
            blob(out, s.as_bytes());
        }
        Wire::Bytes(b) => {
            out.push(b'b');
            blob(out, b);
        }
        Wire::List(items) => {
            out.push(b'l');
            values(out, items);
        }
        Wire::Dict(pairs) => {
            out.push(b'd');
            count(out, pairs.len());
            for (k, v) in pairs {
                value(out, k);
                value(out, v);
            }
        }
        Wire::Handle(handle, _) => {
            out.push(b'h');
            out.extend(handle.to_le_bytes());
        }
    }
}

/// The unread rest of a reply.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn byte(&mut self) -> Option<u8> {
        Some(self.array::<1>()?[0])
    }

    fn count(&mut self) -> Option<usize> {
        Some(u32::from_le_bytes(self.array()?) as usize)
    }

    fn blob(&mut self) -> Option<&'a [u8]> {
        let n = self.count()?;
        self.take(n)
    }

    fn text(&mut self) -> Option<String> {
        String::from_utf8(self.blob()?.to_vec()).ok()
    }

    fn value(&mut self) -> Option<Wire> {
        Some(match self.byte()? {
            b'N' => Wire::None,
            b'T' => Wire::Bool(true),
            b'F' => Wire::Bool(false),
            b'i' => Wire::Int(i64::from_le_bytes(self.array()?)),
            b'f' => Wire::Float(f64::from_le_bytes(self.array()?)),
            b's' => Wire::Str(self.text()?),
            b'b' => Wire::Bytes(self.blob()?.to_vec()),
            b'h' => Wire::Handle(u64::from_le_bytes(self.array()?), self.text()?),
            b'l' => {
                let n = self.count()?;
                Wire::List((0..n).map(|_| self.value()).collect::<Option<_>>()?)
            }
            b'd' => {
                let n = self.count()?;
                let pair = |_| Some((self.value()?, self.value()?));
                Wire::Dict((0..n).map(pair).collect::<Option<_>>()?)
            }
            _ => return None,
        })
    }
}

fn decode(body: &[u8]) -> Option<(Vec<u8>, Reply)> {
    let mut r = Reader(body);
    let status = r.byte()?;
    let printed = r.blob()?.to_vec();
    let reply = match status {
        b'k' => Reply::Value(r.value()?),
        b'e' => Reply::Raised(r.text()?),
        b'm' => Reply::Mismatch(r.text()?),
        _ => return None,
    };
    r.0.is_empty().then_some((printed, reply))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn framed(status: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![status];
        blob(&mut out, b"hi");
        out.extend(body);
        out
    }

    #[test]
    fn a_reply_holds_what_was_printed_and_the_value() {
        let sent = Wire::Dict(vec![(
            Wire::Str("é\n".into()),
            Wire::List(vec![Wire::None]),
        )]);
        let mut body = Vec::new();
        value(&mut body, &sent);
        let got = decode(&framed(b'k', &body));
        assert_eq!(got, Some((b"hi".to_vec(), Reply::Value(sent))));
    }

    #[test]
    fn a_short_or_unknown_reply_is_refused() {
        assert_eq!(decode(&framed(b'k', b"i\x01")), None);
        assert_eq!(decode(&framed(b'?', b"N")), None);
        assert_eq!(decode(&framed(b'k', b"NN")), None);
    }

    /// The whole protocol against a real `python3`, which tests need
    /// already (the conformance oracle).
    #[test]
    fn the_helper_answers_calls_and_keeps_objects() -> Result<(), String> {
        let mut bridge = Bridge::start(".", &[])?;
        let (_, math) = bridge.ask(&Request::Import("math"))?;
        let Reply::Value(Wire::Handle(math, kind)) = math else {
            return Err(format!("no module: {math:?}"));
        };
        assert_eq!(kind, "module");
        let args = [Wire::Float(9.0)];
        let (_, root) = bridge.ask(&Request::Method(math, "sqrt", &args))?;
        assert_eq!(root, Reply::Value(Wire::Float(3.0)));
        let big = [Wire::Int(100)];
        let (_, out) = bridge.ask(&Request::Method(math, "factorial", &big))?;
        assert_eq!(out, Reply::Mismatch("int outside 64 bits".into()));
        let mut function = |module, name| match bridge.ask(&Request::Function(module, name))?.1 {
            Reply::Value(Wire::Handle(id, _)) => Ok::<_, String>(id),
            other => Err(format!("no function: {other:?}")),
        };
        let (sqrt, print) = (function("math", "sqrt")?, function("builtins", "print")?);
        let (_, out) = bridge.ask(&Request::Call(sqrt, "i", &args))?;
        assert_eq!(out, Reply::Mismatch("float".into()));
        let (_, out) = bridge.ask(&Request::Attr(math, "nope"))?;
        assert!(matches!(out, Reply::Raised(m) if m.starts_with("AttributeError: ")));
        let (printed, _) = bridge.ask(&Request::Call(print, "n", &args))?;
        assert_eq!(printed, b"9.0\n");
        bridge.release(math)
    }
}
