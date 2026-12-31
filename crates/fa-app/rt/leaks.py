# The part of a memory check that has to run inside Python. It reports numbers, project file and line
# of allocations, result digests and short failure codes through files in FAST_LEAK_DIR.
# Without arguments it calls the function of job.json itself. With them it runs a server and answers
# request-N.json.
import gc
import json
import os
from pathlib import Path
import runpy
import sys
import threading
import time
import tracemalloc

root = Path.cwd().resolve()
folder = Path(os.environ.pop("FAST_LEAK_DIR", ""))
if not folder.is_absolute() or not folder.is_dir():
    os._exit(1)
if sys.path and Path(sys.path[0]).resolve() == folder.resolve():
    del sys.path[0]
cap = 256 * 1024 * 1024


class ProbeError(Exception):
    pass


class Unstable(Exception):
    pass


def send(name, data):
    temporary = folder / (name + ".tmp")
    temporary.write_text(json.dumps(data), encoding="utf-8")
    os.replace(temporary, folder / name)


def resident_reader():
    # Current resident bytes, where they are cheap to read. Everything this needs is loaded before
    # tracing starts, so that it never shows up as growth.
    try:
        if sys.platform.startswith("linux"):
            def linux():
                with open("/proc/self/statm", "rb") as stats:
                    return int(stats.read().split()[1]) * os.sysconf("SC_PAGE_SIZE")
            return linux
        if sys.platform == "win32":
            import ctypes as c

            kernel = c.WinDLL("kernel32")
            kernel.GetCurrentProcess.restype = c.c_void_p
            process = c.c_void_p(kernel.GetCurrentProcess())
            query = kernel.K32GetProcessMemoryInfo
            # PROCESS_MEMORY_COUNTERS: two DWORDs, then SIZE_T fields. The second is WorkingSetSize.
            counters = (c.c_size_t * 9)()
            working = 2 if c.sizeof(c.c_size_t) == 8 else 3

            def windows():
                counters[0] = c.sizeof(counters)
                if query(process, counters, c.sizeof(counters)):
                    return counters[working]
            return windows
    except (ImportError, AttributeError, OSError):
        pass
    return lambda: None


rss = resident_reader()


def project_file(filename):
    try:
        path = (root / filename).resolve(strict=True)
        return path.relative_to(root).as_posix() if path.is_file() else None
    except (OSError, ValueError, RuntimeError):
        return None


def live_sites():
    totals = {}
    paths = {}
    for stat in tracemalloc.take_snapshot().statistics("lineno"):
        site = stat.traceback[-1]
        if site.lineno <= 0 or site.filename.startswith("<"):
            continue
        if site.filename not in paths:
            paths[site.filename] = project_file(site.filename)
        if paths[site.filename]:
            key = paths[site.filename], site.lineno
            totals[key] = totals.get(key, 0) + stat.size
    return totals


def start_trace():
    global marker
    tracemalloc.start(1)
    # A reset, or a stop and restart, would make the checkpoints incomparable.
    marker = bytes(1024)


def heap():
    if not tracemalloc.is_tracing():
        raise ProbeError
    return tracemalloc.get_traced_memory()[0]


def check_limit(limit):
    if heap() > limit:
        gc.collect()
        if heap() > limit:
            raise ProbeError


def checkpoint(seq, final, baseline):
    gc.collect()
    if tracemalloc.get_object_traceback(marker) is None:
        raise ProbeError
    if baseline is None:
        # Keep the project totals only, and release the snapshot before reading the heap.
        first = live_sites()
        gc.collect()
        baseline = (first, heap() + cap)
    first, limit = baseline
    check_limit(limit)
    reply = dict(seq=seq, bytes=heap(), rss=rss(), sites=[])
    if final:
        grown = [dict(file=file, line=line, bytes=size - first.get((file, line), 0))
                 for (file, line), size in live_sites().items()]
        grown.sort(key=lambda s: (-s["bytes"], s["file"], s["line"]))
        reply["sites"] = [site for site in grown[:8] if site["bytes"] > 0]
    send("reply-%d.json" % seq, reply)
    return baseline


def poll():
    seq = 0
    baseline = None
    while True:
        time.sleep(0.04)
        try:
            request = json.loads((folder / ("request-%d.json" % seq)).read_bytes())
        except (OSError, ValueError):
            continue
        try:
            baseline = checkpoint(seq, request["final"], baseline)
        except Exception:
            send("failed.json", {"error": "probe"})
            os._exit(1)
        if request["final"]:
            return
        seq += 1


def project_paths():
    # Editable installs and PYTHONPATH can point to the original checkout.
    # Imports, including a src layout, have to come from the private copy.
    sys.path.insert(0, str(root))
    src = root / "src"
    if src.is_dir() and src.resolve() == src:
        sys.path.insert(0, str(src))
        return src
    return root


def service(args):
    as_module = args[0] == "-m"
    sys.argv = args[1:] if as_module else args
    project_paths()
    if not as_module and not getattr(sys.flags, "safe_path", False):
        sys.path.insert(0, str(Path(args[0]).resolve().parent))
    start_trace()
    threading.Thread(target=poll, daemon=True).start()
    if as_module:
        runpy.run_module(sys.argv[0], run_name="__main__", alter_sys=True)
    else:
        runpy.run_path(args[0], run_name="__main__")


def digest(value):
    import hashlib

    # Refuse what JSON would change, such as integer keys and tuples.
    nodes = 100000
    chars = 1024 * 1024

    def check(item, depth):
        nonlocal nodes, chars
        nodes -= 1
        if nodes < 0 or depth > 64:
            raise ValueError
        if type(item) is str:
            chars -= len(item)
            if chars < 0:
                raise ValueError
        elif type(item) is list:
            for entry in item:
                check(entry, depth + 1)
        elif type(item) is dict:
            for key, entry in item.items():
                if type(key) is not str:
                    raise ValueError
                check(key, depth + 1)
                check(entry, depth + 1)
        elif item is not None and type(item) not in (int, float, bool):
            raise ValueError

    check(value, 0)
    output = hashlib.sha256()
    remaining = 1024 * 1024
    encoder = json.JSONEncoder(ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False)
    for chunk in encoder.iterencode(value):
        chunk = chunk.encode("utf-8")
        remaining -= len(chunk)
        if remaining < 0:
            raise ValueError
        output.update(chunk)
    return output.hexdigest()


def function():
    status = "probe"
    try:
        import asyncio
        import importlib.util
        import inspect

        job = json.loads((folder / "job.json").read_bytes())
        path = root / job["file"]
        rows = [json.dumps(row) for row in job["inputs"]]
        src = project_paths()
        sys.argv = [str(path)]
        loop = asyncio.new_event_loop()
        asyncio.set_event_loop(loop)
        status = "target"
        parts = path.relative_to(src if path.is_relative_to(src) else root).with_suffix("").parts
        module_name = ".".join(parts[:-1] if len(parts) > 1 and parts[-1] == "__init__" else parts)
        spec = importlib.util.spec_from_file_location(module_name, path)
        module = importlib.util.module_from_spec(spec)
        sys.modules[module_name] = module
        spec.loader.exec_module(module)
        target = getattr(module, job["name"])
        expected = {}

        status = "probe"
        start_trace()
        baseline = None
        for seq in range(11):
            status = "target"
            limit = baseline[1] if baseline else heap() + cap
            for _ in range(job["iterations"]):
                for row in rows:
                    result = target(*json.loads(row))
                    if inspect.isawaitable(result):
                        result = loop.run_until_complete(result)
                    fingerprint = digest(result)
                    del result
                    if expected.setdefault(row, fingerprint) != fingerprint:
                        raise Unstable
                    check_limit(limit)
            status = "probe"
            baseline = checkpoint(seq, seq == 10, baseline)
        send("results.json", [expected[row] for row in rows])
        return 0
    except Unstable:
        status = "unstable"
    except ProbeError:
        status = "probe"
    except BaseException:
        pass
    send("failed.json", {"error": status})
    return 1


if __name__ == "__main__":
    if len(sys.argv) > 1:
        service(sys.argv[1:])
    else:
        # os._exit: pending timers and exit hooks of the project must not keep the process.
        os._exit(function())
