"""Private, line-delimited JSON protocol for the persistent Python REPL."""
import codeop
import json
import os
import sys
import tempfile
import traceback
import types

# Keep control traffic off user-visible file descriptors. User code can write
# to stdout/stderr directly (including subprocesses) without breaking framing,
# and input() gets EOF just as it did with the old noninteractive script.
requests = os.fdopen(os.dup(0), "rb")
responses = os.fdopen(os.dup(1), "wb")
devnull = os.open(os.devnull, os.O_RDWR)
for fd in (0, 1, 2):
    os.dup2(devnull, fd)

user_module = types.ModuleType("__main__")
sys.modules["__main__"] = user_module
namespace = user_module.__dict__
exec("import sys\nfrom math import *", namespace)
compiler = codeop.Compile()


def evaluate(source):
    # Try expression syntax first, then statement syntax. Only retry
    # compilation, never execution, on syntax mismatch.
    try:
        compiled = compiler(source.strip(), "<run-python-repl>", "eval")
    except SyntaxError:
        compiled = None

    if compiled is None:
        exec(compiler(source, "<run-python-repl>", "exec"), namespace)
    else:
        result = eval(compiled, namespace)
        if result is not None:
            namespace["_"] = result
            print(repr(result), flush=True)


for line in requests:
    source = json.loads(line)
    status = 0
    # The OS-level redirection also captures output from child processes and
    # APIs like os.write. Files avoid waiting on a full output pipe.
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        original_stdout, original_stderr = sys.stdout, sys.stderr
        os.dup2(out.fileno(), 1)
        os.dup2(err.fileno(), 2)
        try:
            evaluate(source)
        except BaseException as exc:
            status = 1
            # Hide worker implementation frames; preserve user frames.
            tb = exc.__traceback__
            while tb is not None and tb.tb_frame.f_code.co_filename != "<run-python-repl>":
                tb = tb.tb_next
            traceback.print_exception(type(exc), exc, tb)
        finally:
            for stream in (sys.stdout, sys.stderr, original_stdout, original_stderr):
                try:
                    stream.flush()
                except Exception:
                    pass
            sys.stdout, sys.stderr = original_stdout, original_stderr
            os.dup2(devnull, 1)
            os.dup2(devnull, 2)

        out.seek(0)
        err.seek(0)
        reply = {
            "exit_code": status,
            "stdout": out.read().decode("utf-8", errors="replace"),
            "stderr": err.read().decode("utf-8", errors="replace"),
        }
        responses.write(json.dumps(reply).encode("utf-8") + b"\n")
        responses.flush()
