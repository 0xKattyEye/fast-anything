"""Small slow programs with a known cause. Runs `fast find` on each and says whether it names it.
   python cases.py FAST LANGUAGE..."""
import json, os, pathlib, re, shutil, subprocess, sys, tempfile, time

SEARCH = {"Repeated search", "Nested loop", "Growing an array"}
READ = {"Repeated I/O", "I/O inside a loop"}
SLEEP = {"Idle wait", "Sequential waits", "Serial waits"}
LOCK, CHILD = {"Lock wait"}, {"Process"}
RATES = "".join(f"k{i}={i * 7}\n" for i in range(20000))

JAVA = {
"calc": (SEARCH, "CALC", {"App.java": """import java.util.*;

public class App {
    static int dedupe(int n) {
        List<Integer> s = new ArrayList<>();
        for (int i = 0; i < n; i++) {
            if (!s.contains(i)) s.add(i); // CALC
        }
        return s.size();
    }

    public static void main(String[] args) {
        System.out.println(dedupe(90000));
    }
}
"""}),
"sleep": (SLEEP, "SLEEP", {"App.java": """public class App {
    static int fetch(int i) throws Exception {
        Thread.sleep(60); // SLEEP
        return i * 2;
    }

    static int loadAll() throws Exception {
        int t = 0;
        for (int i = 0; i < 25; i++) t += fetch(i);
        return t;
    }

    public static void main(String[] args) throws Exception {
        System.out.println(loadAll());
    }
}
"""}),
"lock": (LOCK, "LOCK", {"App.java": """public class App {
    static final Object GATE = new Object();
    static int total;

    static void writeRow(int i) throws Exception {
        synchronized (GATE) { // LOCK
            Thread.sleep(8);
            total += i;
        }
    }

    public static void main(String[] args) throws Exception {
        Thread[] all = new Thread[8];
        for (int w = 0; w < 8; w++) {
            all[w] = new Thread(() -> {
                try {
                    for (int i = 0; i < 25; i++) writeRow(i);
                } catch (Exception e) {
                    throw new RuntimeException(e);
                }
            });
            all[w].start();
        }
        for (Thread t : all) t.join();
        System.out.println(total);
    }
}
"""}),
"rlock": (LOCK, "LOCK", {"App.java": """import java.util.concurrent.*;
import java.util.concurrent.locks.ReentrantLock;

public class App {
    static final ReentrantLock GATE = new ReentrantLock();
    static int total;

    static int writeRow(int i) throws Exception {
        GATE.lock(); // LOCK
        try {
            Thread.sleep(8);
            total += i;
        } finally {
            GATE.unlock();
        }
        return i;
    }

    public static void main(String[] args) throws Exception {
        try (ExecutorService pool = Executors.newFixedThreadPool(8)) {
            for (int i = 0; i < 200; i++) {
                int row = i;
                pool.submit(() -> writeRow(row));
            }
        }
        System.out.println(total);
    }
}
"""}),
"read": (READ, "READ", {"rates.txt": RATES, "App.java": """import java.nio.file.*;

public class App {
    static int rate(int k) throws Exception {
        String data = Files.readString(Path.of("rates.txt")); // READ
        return data.substring(0, 100 + k).split("=").length;
    }

    public static void main(String[] args) throws Exception {
        int t = 0;
        for (int i = 0; i < 12000; i++) t += rate(i % 50);
        System.out.println(t);
    }
}
"""}),
"child": (CHILD, "CHILD", {"App.java": """public class App {
    static int version() throws Exception {
        Process p = new ProcessBuilder("git", "--version").start(); // CHILD
        int n = p.getInputStream().readAllBytes().length; // CHILD
        p.waitFor(); // CHILD
        return n;
    }

    public static void main(String[] args) throws Exception {
        int t = 0;
        for (int i = 0; i < 150; i++) t += version();
        System.out.println(t > 0);
    }
}
"""}),
"healthy": (None, "", {"App.java": """public class App {
    static long mix(long seed, int rounds) {
        long x = seed;
        for (int i = 0; i < rounds; i++) {
            x ^= x << 13;
            x ^= x >>> 7;
            x ^= x << 17;
        }
        return x;
    }

    public static void main(String[] args) {
        long t = 0;
        for (int i = 0; i < 40; i++) t += mix(i + 1, 30_000_000);
        System.out.println(t);
    }
}
"""}),
"mix": ({"UNIQUE": SEARCH, "LOAD": READ, "NOTIFY": SLEEP}, "", {"data/rates.txt": RATES, "src/shop/Main.java": """package shop;

import java.util.ArrayList;
import java.util.List;

public class Main {
    static int unique(int n) {
        List<String> seen = new ArrayList<>();
        for (int i = 0; i < n; i++) {
            String key = "k" + i;
            if (!seen.contains(key)) seen.add(key); // UNIQUE
        }
        return seen.size();
    }

    public static void main(String[] args) throws Exception {
        int total = unique(20000);
        Rates rates = new Rates("data/rates.txt");
        for (int i = 0; i < 9000; i++) total += rates.load(i);
        for (int i = 0; i < 18; i++) total += Notifier.send(i);
        System.out.println(total);
    }
}
""", "src/shop/Rates.java": """package shop;

import java.nio.file.Files;
import java.nio.file.Path;

public class Rates {
    private final String path;

    Rates(String path) {
        this.path = path;
    }

    int load(int i) throws Exception {
        byte[] data = Files.readAllBytes(Path.of(path)); // LOAD
        return data[i];
    }
}
""", "src/shop/Notifier.java": """package shop;

public class Notifier {
    static int send(int i) throws Exception {
        Thread.sleep(50); // NOTIFY
        return i;
    }
}
"""}),
}

KOTLIN = {
"calc": (SEARCH, "CALC", {"app.kt": """fun dedupe(n: Int): Int {
    val s = mutableListOf<Int>()
    for (i in 0 until n) {
        if (i !in s) s.add(i) // CALC
    }
    return s.size
}

fun main() {
    println(dedupe(90000))
}
"""}),
"sleep": (SLEEP, "SLEEP", {"app.kt": """class Api {
    fun fetch(i: Int): Int {
        Thread.sleep(60) // SLEEP
        return i * 2
    }
}

fun main() {
    val api = Api()
    println((0 until 25).sumOf { api.fetch(it) })
}
"""}),
"lock": (LOCK, "LOCK", {"app.kt": """import kotlin.concurrent.thread

object Store {
    private val gate = Any()
    var total = 0

    fun writeRow(i: Int) {
        synchronized(gate) { // LOCK
            Thread.sleep(8)
            total += i
        }
    }
}

fun main() {
    val all = List(8) { thread { repeat(25) { Store.writeRow(it) } } }
    all.forEach { it.join() }
    println(Store.total)
}
"""}),
"read": (READ, "READ", {"rates.txt": RATES, "app.kt": """import java.io.File

fun rate(k: Int): Int {
    val data = File("rates.txt").readText() // READ
    return data.substring(0, 100 + k).split("=").size
}

fun main() {
    var t = 0
    for (i in 0 until 12000) t += rate(i % 50)
    println(t)
}
"""}),
"child": (CHILD, "CHILD", {"app.kt": """fun version(): Int {
    val p = ProcessBuilder("git", "--version").start() // CHILD
    val n = p.inputStream.readBytes().size // CHILD
    p.waitFor() // CHILD
    return n
}

fun main() {
    var t = 0
    repeat(150) { t += version() }
    println(t > 0)
}
"""}),
"mix": ({"UNIQUE": SEARCH, "LOAD": READ, "NOTIFY": SLEEP}, "", {"data/rates.txt": RATES, "src/Main.kt": """package shop

fun unique(n: Int): Int {
    val seen = ArrayList<String>()
    for (i in 0 until n) {
        val key = "k$i"
        if (!seen.contains(key)) seen.add(key) // UNIQUE
    }
    return seen.size
}

fun main() {
    var total = unique(20000)
    val rates = Rates("data/rates.txt")
    for (i in 0 until 9000) total += rates.load(i)
    (0 until 18).forEach { total += Notifier.send(it) }
    println(total)
}
""", "src/Services.kt": """package shop

import java.io.File

class Rates(private val path: String) {
    fun load(i: Int): Int {
        val data = File(path).readBytes() // LOAD
        return data[i].toInt()
    }
}

object Notifier {
    fun send(i: Int): Int {
        Thread.sleep(50) // NOTIFY
        return i
    }
}
"""}),
}

WINDOWS = os.name == "nt"
def java(d, files):
    if "App.java" in files: return ["java", "App.java"]
    subprocess.run(["javac", "-d", "out", *[f for f in files if f.endswith(".java")]], cwd=d, check=True)
    return ["java", "-cp", "out", "shop.Main"]
def kotlin(d, files):
    subprocess.run([shutil.which("kotlinc"), *[f for f in files if f.endswith(".kt")], "-include-runtime", "-d", "app.jar"], cwd=d, check=True)
    return ["java", "-jar", "app.jar"]
LANGUAGES = {"java": (JAVA, java), "kotlin": (KOTLIN, kotlin)}

def score(name, case, build, fast, top):
    want, tag, files = case
    d = top / name
    for path, text in files.items():
        (d / path).parent.mkdir(parents=True, exist_ok=True)
        (d / path).write_bytes(text.encode())
    command = build(d, files)
    began = time.time()
    subprocess.run(command, cwd=d, check=True, stdout=subprocess.DEVNULL)
    plain = time.time() - began
    run = subprocess.run([fast, "find", "--json", "--", *command], cwd=d, capture_output=True, text=True, encoding="utf-8",
        env={**os.environ, "FAST_ANYTHING_HOME": str(top / "home" / name)}, stdin=subprocess.DEVNULL)
    try: said = json.loads(run.stdout)
    except ValueError: said = {}
    rows = []
    for f in said.get("findings", []):
        w = f.get("where") or {}
        try: line = (d / w["file"]).read_text().split("\n")[w["line"] - 1]
        except Exception: line = ""
        rows.append((f["kind"], f"{w.get('file')}:{w.get('line')} {w.get('function')} {f['share']:.2f} {f['certainty']}", line))
    wants = want if isinstance(want, dict) else {tag: want} if want else {}
    left = {t: k for t, k in wants.items() if not any(t in line and kind in k for kind, _, line in rows)}
    good = not left and run.returncode == 0 if want else run.returncode == 0 and all(kind == "CPU time" or kind == "Outside" for kind, *_ in rows)
    print(f"{'GOOD' if good else 'WRONG'} {name} plain {plain:.1f}s find {time.time() - began - plain:.1f}s", flush=True)
    for kind, text, line in rows: print(f"     {kind} | {text} | {line.strip()}")
    print("     account:", "; ".join(f"{a['title']} {a['share']:.2f}" for a in said.get("account", [])))
    if not good:
        print("     missing:", list(left), "| notes:", said.get("notes"), "| error:", said.get("error"), run.stderr[-600:])
        for f in said.get("findings", []): print("     ", json.dumps(f)[:900])
    return good

if __name__ == "__main__":
    fast, top, bad, n = os.path.abspath(sys.argv[1]), pathlib.Path(tempfile.mkdtemp()).resolve(), 0, 0
    for language in sys.argv[2:]:
        cases, build = LANGUAGES[language]
        for name, case in cases.items():
            n += 1
            try: bad += not score(f"{language}-{name}", case, build, fast, top)
            except Exception as e: bad += 1; print("WRONG", language, name, repr(e)[:600])
    print(f"{n - bad} of {n}")
    sys.exit(bool(bad))
