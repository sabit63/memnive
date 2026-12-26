"""Drive a real terminal wizard using only a synthetic home and expected prompts."""
import errno
import json
import os
import pty
import select
import subprocess
import sys
import termios
import time

binary, home, cwd, specification = sys.argv[1:]
specification = json.loads(specification)
master, slave = pty.openpty()
environment = dict(os.environ, HOME=home, USERPROFILE=home, PATH=os.path.join(home, "bin"))
environment["TERM"] = specification.get("term", "xterm-256color")
environment.update(specification.get("env", {}))
for name in ("XDG_DATA_HOME", "XDG_BIN_HOME", "LOCALAPPDATA"):
    environment.pop(name, None)
process = subprocess.Popen([binary, *specification["args"], "--home", home], cwd=cwd, env=environment, stdin=slave, stdout=slave, stderr=slave)
os.close(slave)
output = bytearray()
position = 0
prompt_offset = 0
ready_at = None
deadline = time.monotonic() + 30
try:
    while time.monotonic() < deadline:
        if select.select([master], [], [], 0.1)[0]:
            try:
                chunk = os.read(master, 65536)
            except OSError as error:
                if error.errno == errno.EIO:
                    break
                raise
            if not chunk:
                break
            output.extend(chunk)
        while position < len(specification["answers"]):
            prompt, answer = specification["answers"][position]
            if prompt.encode() not in output[prompt_offset:]:
                break
            # A heading is printed before raw input starts. In canonical mode,
            # Ctrl-C is a terminal signal rather than a key for the prompt.
            if environment["TERM"] != "dumb" and termios.tcgetattr(master)[3] & (termios.ICANON | termios.ISIG):
                break
            # "after" leaves the prompt open for that many seconds first.
            if ready_at is None:
                ready_at = time.monotonic()
            if isinstance(answer, dict) and time.monotonic() - ready_at < answer.get("after", 0):
                break
            ready_at = None
            if isinstance(answer, dict) and "replace" in answer:
                os.replace(*answer["replace"])
            keys = answer["keys"] if isinstance(answer, dict) else answer + "\n"
            prompt_offset = len(output)
            os.write(master, keys.encode())
            position += 1
        if process.poll() is not None:
            break
    try:
        status = process.wait(timeout=1)
    except subprocess.TimeoutExpired as error:
        raise RuntimeError(f"Wizard stalled at prompt {position}: {output.decode(errors='replace')}") from error
    if position != len(specification["answers"]):
        raise RuntimeError(f"Wizard stopped before prompt {position}: {output.decode(errors='replace')}")
    print(json.dumps({"status": status, "output": output.decode(errors="replace")}))
finally:
    if process.poll() is None:
        process.kill()
        process.wait()
    os.close(master)
