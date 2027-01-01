// C# side of fast-anything's scan. The CLI runs it as
//     FastAnythingTools describe <file list> <out.json>   every method in the app's sources (Roslyn)
//     FastAnythingTools trace <dir> <out.json>            sampled and awaiting stacks of the .nettrace files in dir
// and loads it into the app as a startup hook to stop it after scan --duration.
// Not meant to be run by hand.
using System.Reflection.Metadata;
using System.Reflection.Metadata.Ecma335;
using System.Reflection.PortableExecutable;
using System.Text;
using System.Text.Json;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Microsoft.CodeAnalysis.CSharp.Syntax;
using Microsoft.Diagnostics.Tracing;
using Microsoft.Diagnostics.Tracing.Etlx;
using Microsoft.Diagnostics.Tracing.Parsers;
using Microsoft.Diagnostics.Tracing.Parsers.Clr;

static class Tools
{
    static int Main(string[] args)
    {
        if (args.Length != 3) { Console.Error.WriteLine("usage: describe|trace <in> <out>"); return 2; }
        object result = args[0] switch
        {
            "describe" => Describe.Run(File.ReadAllLines(args[1]).Where(l => l.Trim().Length > 0).Select(l => l.Trim())),
            "trace" => Trace.Run(args[1]),
            _ => throw new ArgumentException(args[0]),
        };
        File.WriteAllText(args[2], JsonSerializer.Serialize(result), new UTF8Encoding(false));
        return 0;
    }
}

// Loaded into the app (DOTNET_STARTUP_HOOKS) when a scan has a --duration: ends the app cleanly once the time is
// up, so the runtime finishes writing its trace. GUIs and servers don't exit on their own.
public static class StartupHook
{
    public static void Initialize()
    {
        if (!int.TryParse(Environment.GetEnvironmentVariable("FAST_ANYTHING_STOP_AFTER_MS"), out var ms)) return;
        new Thread(() => { Thread.Sleep(ms); Environment.Exit(0); }) { IsBackground = true, Name = "fast-anything stop" }.Start();
    }
}

static class Trace
{
    sealed record Stack(List<string> frames, List<int> lines, bool awaited);

    // The stacks seen, and the ticks of the sampler: how long each stood for, and which thread was where.
    // A task that is awaited holds no thread, so it counts as one of its own while the wait lasts.
    public static object Run(string dir)
    {
        var stacks = new List<Stack>();
        var known = new Dictionary<string, int>();
        var ticks = new Dictionary<string, (double weight, List<int[]> samples)>();
        int files = 0;
        foreach (var path in Directory.GetFiles(dir, "*.nettrace"))
        {
            files++;
            var etlx = Path.ChangeExtension(path, ".etlx");
            using var log = new TraceLog(TraceLog.CreateFromEventPipeDataFile(path, etlx));
            using var source = new Lines(path);
            int Id(TraceEvent ev, bool awaited)
            {
                var frames = new List<string>();
                var lines = new List<int>();
                for (var cs = ev.CallStack(); cs != null; cs = cs.Caller)
                {
                    var m = cs.CodeAddress.Method;
                    if (m == null) continue;
                    frames.Add(m.FullMethodName);
                    lines.Add(source.Of(cs.CodeAddress));
                }
                if (frames.Count == 0) return -1;
                var key = awaited + "|" + string.Join("|", frames) + "|" + string.Join(",", lines);
                if (!known.TryGetValue(key, out var id))
                {
                    known[key] = id = stacks.Count;
                    stacks.Add(new Stack(frames, lines, awaited));
                }
                return id;
            }
            var open = new Dictionary<int, (double from, int stack, int number)>();
            var awaits = new List<(double from, double to, int stack, int number)>();
            var samples = new List<(double time, int thread, int stack)>();
            int number = 0;
            foreach (var ev in log.Events)
            {
                if (ev.ProviderName == "Microsoft-DotNETCore-SampleProfiler")
                {
                    int id = Id(ev, false);
                    if (id >= 0) samples.Add((ev.TimeStampRelativeMSec, ev.ThreadID + 1_000_000 * files, id));
                }
                else if (ev.ProviderName == "System.Threading.Tasks.TplEventSource" && ev.EventName.StartsWith("TaskWait/"))
                {
                    int task = (int)ev.PayloadByName("TaskID");
                    if (ev.EventName == "TaskWait/Stop")
                    {
                        if (open.Remove(task, out var w)) awaits.Add((w.from, ev.TimeStampRelativeMSec, w.stack, w.number));
                    }
                    // A thread that blocks on a task is seen by the sampler.
                    else if (ev.PayloadStringByName("Behavior") == "Asynchronous")
                    {
                        int id = Id(ev, true);
                        if (id >= 0) open[task] = (ev.TimeStampRelativeMSec, id, ++number);
                    }
                }
            }
            if (samples.Count == 0) continue;
            double last = samples[^1].time;
            awaits.AddRange(open.Values.Select(w => (w.from, last, w.stack, w.number)));
            awaits.Sort((x, y) => x.from.CompareTo(y.from));
            var running = new List<(double from, double to, int stack, int number)>();
            int next = 0;
            double before = samples[0].time - 1;
            // The threads of one tick are read within microseconds of each other.
            for (int i = 0, end; i < samples.Count; i = end)
            {
                double now = samples[i].time;
                for (end = i + 1; end < samples.Count && samples[end].time - now < 0.5; end++) { }
                while (next < awaits.Count && awaits[next].from <= now) running.Add(awaits[next++]);
                running.RemoveAll(w => w.to <= now);
                var seen = samples.GetRange(i, end - i).Select(s => new[] { s.thread, s.stack })
                    .Concat(running.Select(w => new[] { -w.number - 1_000_000 * files, w.stack })).OrderBy(s => s[0]).ToList();
                var key = string.Join(";", seen.Select(s => s[0] + ":" + s[1]));
                var weight = (now - before) / 1000;
                ticks[key] = ticks.TryGetValue(key, out var t) ? (t.weight + weight, t.samples) : (weight, seen);
                before = now;
            }
        }
        return new { stacks, ticks = ticks.Values.Select(t => new { t.weight, t.samples }) };
    }
}

// The source line of a sampled address. A method compiled again (tiered compilation) has a map of its own from
// machine code to IL, which TraceLog mixes up, so they are read here. The portable PDB gives the line of the IL.
sealed class Lines : IDisposable
{
    readonly List<(ulong start, ulong end, (long, long) version)> code = [];
    readonly Dictionary<(long, long), (int native, int il)[]> maps = [];
    readonly Dictionary<string, (MetadataReaderProvider pdb, MetadataReader reader)?> modules = [];
    readonly Dictionary<ulong, int> found = [];

    public Lines(string path)
    {
        using var source = new EventPipeEventSource(path);
        void Load(MethodLoadUnloadVerboseTraceData d) =>
            code.Add((d.MethodStartAddress, d.MethodStartAddress + (ulong)d.MethodSize, (d.MethodID, d.ReJITID)));
        void Map(MethodILToNativeMapTraceData d) =>
            maps[(d.MethodID, d.ReJITID)] = Enumerable.Range(0, d.CountOfMapEntries)
                .Select(i => (native: d.NativeOffset(i), il: d.ILOffset(i))).Where(e => e.il >= 0).OrderBy(e => e.native).ToArray();
        source.Clr.MethodLoadVerbose += Load;
        source.Clr.MethodILToNativeMap += Map;
        var rundown = new ClrRundownTraceEventParser(source);
        rundown.MethodDCStopVerbose += Load;
        rundown.MethodILToNativeMapDCStop += Map;
        source.Process();
        code.Sort((x, y) => x.start.CompareTo(y.start));
    }

    public int Of(TraceCodeAddress address)
    {
        if (found.TryGetValue(address.Address, out var line)) return line;
        int low = 0, high = code.Count;
        while (low < high)
        {
            int mid = (low + high) / 2;
            if (code[mid].start <= address.Address) low = mid + 1; else high = mid;
        }
        if (low > 0 && address.Address < code[low - 1].end && maps.TryGetValue(code[low - 1].version, out var map))
        {
            // The address is that of the next instruction after a call, so the entry before it counts.
            int offset = (int)(address.Address - code[low - 1].start);
            var before = map.LastOrDefault(e => e.native < offset);
            line = LineOf(address.ModuleFile?.FilePath, address.Method.MethodToken, before.il);
        }
        return found[address.Address] = line;
    }

    // TraceLog tells every path in small letters. Linux has the file only under its own name.
    static string? Real(string path)
    {
        if (File.Exists(path)) return path;
        // Hidden folders count as well: they are left out unless told otherwise.
        var any = new EnumerationOptions
        {
            MatchCasing = MatchCasing.CaseInsensitive, IgnoreInaccessible = true, AttributesToSkip = 0,
        };
        IEnumerable<string> found = [Path.GetPathRoot(path) ?? ""];
        foreach (var part in path.Split('/', StringSplitOptions.RemoveEmptyEntries))
            found = found.Where(Directory.Exists).SelectMany(dir =>
                Directory.EnumerateFileSystemEntries(dir, part, any).Append(Path.Combine(dir, part)).Distinct());
        return OperatingSystem.IsWindows() ? null : found.FirstOrDefault(File.Exists);
    }

    int LineOf(string? dll, int token, int il)
    {
        if (dll == null || token == 0) return 0;
        if (!modules.TryGetValue(dll, out var module))
        {
            module = null;
            if (Real(dll) is { } file)
            {
                using var pe = new PEReader(File.OpenRead(file));
                if (pe.TryOpenAssociatedPortablePdb(file, p => File.Exists(p) ? File.OpenRead(p) : null, out var pdb, out _))
                    module = (pdb!, pdb!.GetMetadataReader());
            }
            modules[dll] = module;
        }
        if (module == null) return 0;
        var method = MetadataTokens.MethodDefinitionHandle(token & 0xFFFFFF);
        int line = 0;
        foreach (var point in module.Value.reader.GetMethodDebugInformation(method.ToDebugInformationHandle()).GetSequencePoints())
        {
            if (point.Offset > il) break;
            if (!point.IsHidden) line = point.StartLine;
        }
        return line;
    }

    public void Dispose()
    {
        foreach (var module in modules.Values) module?.pdb.Dispose();
    }
}

static class Describe
{
    static readonly HashSet<string> Io = ["Console", "File", "Directory", "Path", "FileInfo", "DirectoryInfo", "FileStream",
        "StreamReader", "StreamWriter", "HttpClient", "WebClient", "Socket", "TcpClient", "Process", "Thread", "Task",
        "Parallel", "ThreadPool", "Environment", "Debug", "Trace", "Logger", "ILogger", "Registry", "Timer"];
    static readonly HashSet<string> NondetCalls = ["Guid.NewGuid", "Random.Shared", "Stopwatch.StartNew", "Stopwatch.GetTimestamp",
        "DateTime.Now", "DateTime.UtcNow", "DateTimeOffset.Now", "DateTimeOffset.UtcNow", "DateTime.Today", "Environment.TickCount",
        "Environment.TickCount64", "RandomNumberGenerator"];
    static readonly HashSet<string> NondetNew = ["Random", "Stopwatch"];
    static readonly HashSet<string> Scalars = ["int", "long", "double", "float", "bool", "short", "byte", "sbyte", "uint",
        "ulong", "ushort", "char", "string", "Int32", "Int64", "Double", "Single", "Boolean", "Int16", "Byte", "SByte",
        "UInt32", "UInt64", "UInt16", "Char", "String"];
    static readonly HashSet<string> Lists = ["List", "IList", "IReadOnlyList", "ICollection", "IReadOnlyCollection", "IEnumerable"];
    static readonly HashSet<string> Maps = ["Dictionary", "IDictionary", "IReadOnlyDictionary", "SortedDictionary"];

    public static object Run(IEnumerable<string> files)
    {
        var methods = new List<object>();
        foreach (var path in files)
        {
            var src = File.ReadAllText(path);
            var lines = src.Replace("\r", "").Split('\n');
            var seen = new HashSet<(int, string)>();
            void Read(SyntaxTree tree)
            {
                foreach (var type in tree.GetRoot().DescendantNodes().OfType<TypeDeclarationSyntax>())
                    foreach (var m in type.Members)
                        if (m is MethodDeclarationSyntax method)
                        {
                            if (seen.Add((m.SpanStart, method.Identifier.Text))) methods.Add(Method(method, type, tree, lines));
                        }
                        else foreach (var (name, node, parms, why) in Others(m))
                            if (seen.Add((node.SpanStart, name))) methods.Add(Other(name, node, parms, why, type, tree, lines));
            }
            var plain = CSharpSyntaxTree.ParseText(src, path: path);
            Read(plain);
            // Which symbols a build defines is for MSBuild to know. A method that is only there with some of
            // them is read as well, and the names that ran decide.
            var symbols = plain.GetRoot().DescendantTrivia().Select(t => t.GetStructure()).OfType<ConditionalDirectiveTriviaSyntax>()
                .SelectMany(d => d.Condition.DescendantNodesAndSelf().OfType<IdentifierNameSyntax>().Select(n => n.Identifier.Text)).Distinct().ToList();
            if (symbols.Count > 0)
                Read(CSharpSyntaxTree.ParseText(src, new CSharpParseOptions(preprocessorSymbols: symbols), path));
        }
        return methods;
    }

    // Constructors and the code of properties take time like methods do, under the names the runtime gives them.
    static IEnumerable<(string, SyntaxNode, ParameterListSyntax?, string)> Others(MemberDeclarationSyntax m)
    {
        if (m is ConstructorDeclarationSyntax c)
            yield return (c.Modifiers.Any(x => x.Text == "static") ? ".cctor" : ".ctor", c, c.ParameterList, "a constructor");
        else if (m is OperatorDeclarationSyntax o)
            yield return ("op_" + o.OperatorToken.Text, o, o.ParameterList, "an operator");
        else if (m is BasePropertyDeclarationSyntax p)
        {
            string name = p is PropertyDeclarationSyntax named ? named.Identifier.Text : "Item";
            if (p is PropertyDeclarationSyntax { ExpressionBody: not null } or IndexerDeclarationSyntax { ExpressionBody: not null })
                yield return ("get_" + name, p, null, "a property");
            // One without a body is a field in disguise.
            foreach (var a in p.AccessorList?.Accessors.Where(a => a.Body != null || a.ExpressionBody != null) ?? [])
                yield return ((a.Keyword.Text == "get" ? "get_" : "set_") + name, a, null, "a property");
        }
    }

    static object Other(string name, SyntaxNode node, ParameterListSyntax? parms, string why, TypeDeclarationSyntax type, SyntaxTree tree, string[] lines)
    {
        var chain = node.Ancestors().OfType<TypeDeclarationSyntax>().Reverse().Select(t => t.Identifier.Text).ToList();
        string ns = Ns(type);
        var span = tree.GetLineSpan(node.Span);
        int first = span.StartLinePosition.Line, last = span.EndLinePosition.Line;
        return new
        {
            @class = (ns.Length > 0 ? ns + "." : "") + string.Join("+", chain),
            owner = string.Join(".", chain),
            name,
            path = tree.FilePath,
            line = first + 1,
            end_line = last + 1,
            @params = parms?.Parameters.Select(p => (object)new { name = p.Identifier.Text, annotation = p.Type?.ToString() ?? "?" }).ToList() ?? [],
            returns = "",
            blockers = new List<string> { why },
            warnings = new List<string>(),
            calls = new List<string>(),
            source = string.Join("\n", lines[first..Math.Min(last + 1, lines.Length)]),
        };
    }

    static string Ns(SyntaxNode n)
    {
        var parts = n.Ancestors().OfType<BaseNamespaceDeclarationSyntax>().Select(x => x.Name.ToString()).Reverse();
        return string.Join(".", parts);
    }

    public static bool Supported(string t)
    {
        t = t.Replace(" ", "").Replace("System.Collections.Generic.", "").Replace("System.", "");
        if (t.EndsWith("?")) t = t[..^1];
        if (Scalars.Contains(t)) return true;
        if (t.EndsWith("[]")) return Supported(t[..^2]);
        int lt = t.IndexOf('<');
        if (lt < 0 || !t.EndsWith(">")) return false;
        string raw = t[..lt], inner = t[(lt + 1)..^1];
        if (Lists.Contains(raw)) return Supported(inner);
        if (Maps.Contains(raw) && (inner.StartsWith("string,") || inner.StartsWith("String,"))) return Supported(inner[(inner.IndexOf(',') + 1)..]);
        return false;
    }

    static object Method(MethodDeclarationSyntax m, TypeDeclarationSyntax type, SyntaxTree tree, string[] lines)
    {
        var chain = m.Ancestors().OfType<TypeDeclarationSyntax>().Reverse().Select(t => t.Identifier.Text).ToList();
        string ns = Ns(type);
        string cls = (ns.Length > 0 ? ns + "." : "") + string.Join("+", chain);
        string name = m.Identifier.Text;
        var mods = m.Modifiers.Select(x => x.Text).ToHashSet();
        var blockers = new List<string>();
        var warnings = new List<string>();
        if (!mods.Contains("static")) blockers.Add("instance method");
        if (name == "Main") blockers.Add("the entry point");
        if (m.TypeParameterList != null) blockers.Add("generic method");
        if (m.Ancestors().OfType<TypeDeclarationSyntax>().Any(t => t.TypeParameterList != null)) blockers.Add("in a generic class");
        if (mods.Contains("async")) blockers.Add("async");
        if (mods.Contains("unsafe") || mods.Contains("extern") || mods.Contains("partial")) blockers.Add(string.Join(" ", mods.Intersect(["unsafe", "extern", "partial"])));
        if (m.Body == null) blockers.Add(m.ExpressionBody != null ? "expression-bodied (give it a { } body)" : "has no body");
        string returns = m.ReturnType.ToString();
        if (returns == "void") blockers.Add("returns nothing (void)");
        else if (!Supported(returns)) blockers.Add("returns a " + returns);
        var parms = new List<object>();
        var locals = new HashSet<string>();
        foreach (var p in m.ParameterList.Parameters)
        {
            string t = p.Type?.ToString() ?? "?";
            var pm = p.Modifiers.Select(x => x.Text).ToList();
            if (pm.Contains("ref") || pm.Contains("out") || pm.Contains("in")) blockers.Add($"takes {string.Join(" ", pm)} {t}");
            else if (pm.Contains("params")) blockers.Add("takes params");
            else if (pm.Contains("this")) blockers.Add("extension method");
            else if (!Supported(t)) blockers.Add("takes a " + t);
            locals.Add(p.Identifier.Text);
            parms.Add(new { name = p.Identifier.Text, annotation = t, @default = p.Default?.Value.ToString() });
        }
        var fields = type.Members.OfType<FieldDeclarationSyntax>().SelectMany(f => f.Declaration.Variables.Select(v => v.Identifier.Text))
            .Concat(type.Members.OfType<PropertyDeclarationSyntax>().Select(p => p.Identifier.Text)).ToHashSet();
        var statics = type.Members.OfType<MethodDeclarationSyntax>().Where(x => x.Modifiers.Any(t => t.Text == "static"))
            .Select(x => x.Identifier.Text).ToHashSet();
        var io = new List<string>();
        var nondet = new List<string>();
        var helpers = new List<string>();
        bool writesStatic = false;
        SyntaxNode? body = (SyntaxNode?)m.Body ?? m.ExpressionBody;
        if (body != null)
        {
            foreach (var n in body.DescendantNodes())
            {
                switch (n)
                {
                    case VariableDeclaratorSyntax v: locals.Add(v.Identifier.Text); break;
                    case SingleVariableDesignationSyntax d: locals.Add(d.Identifier.Text); break;
                    case ForEachStatementSyntax f: locals.Add(f.Identifier.Text); break;
                }
            }
            foreach (var n in body.DescendantNodes())
            {
                if (n is MemberAccessExpressionSyntax ma)
                {
                    string s = ma.ToString().Replace("System.", "");
                    string head = ma.Expression.ToString().Replace("System.", "");
                    head = head.Contains('.') ? head[(head.LastIndexOf('.') + 1)..] : head;
                    if (Io.Contains(head) && !locals.Contains(head)) Add(io, s);
                    if (NondetCalls.Contains(s) || NondetCalls.Contains(head)) Add(nondet, s);
                }
                if (n is ObjectCreationExpressionSyntax oc)
                {
                    string t = oc.Type.ToString();
                    t = t.Contains('<') ? t[..t.IndexOf('<')] : t;
                    t = t.Contains('.') ? t[(t.LastIndexOf('.') + 1)..] : t;
                    if (NondetNew.Contains(t)) Add(nondet, "new " + t);
                    if (Io.Contains(t)) Add(io, "new " + t);
                }
                if (n is InvocationExpressionSyntax inv)
                {
                    string callee = inv.Expression switch
                    {
                        IdentifierNameSyntax id => id.Identifier.Text,
                        MemberAccessExpressionSyntax ma2 when ma2.Expression.ToString() == type.Identifier.Text => ma2.Name.Identifier.Text,
                        _ => "",
                    };
                    if (callee.Length > 0 && callee != name && statics.Contains(callee)) Add(helpers, callee);
                }
                ExpressionSyntax? target = n switch
                {
                    AssignmentExpressionSyntax a => a.Left,
                    PrefixUnaryExpressionSyntax u when u.IsKind(SyntaxKind.PreIncrementExpression) || u.IsKind(SyntaxKind.PreDecrementExpression) => u.Operand,
                    PostfixUnaryExpressionSyntax u => u.Operand,
                    _ => null,
                };
                if (target is IdentifierNameSyntax tid && fields.Contains(tid.Identifier.Text) && !locals.Contains(tid.Identifier.Text)) writesStatic = true;
                if (target is MemberAccessExpressionSyntax tma && tma.Expression.ToString() == type.Identifier.Text && fields.Contains(tma.Name.Identifier.Text)) writesStatic = true;
                if (target is ElementAccessExpressionSyntax ea && ea.Expression is IdentifierNameSyntax eid && fields.Contains(eid.Identifier.Text) && !locals.Contains(eid.Identifier.Text)) writesStatic = true;
            }
        }
        if (io.Count > 0) blockers.Add("does I/O: " + string.Join(", ", io.Take(3)));
        if (nondet.Count > 0) blockers.Add("not deterministic: " + string.Join(", ", nondet.Take(3)));
        if (writesStatic) blockers.Add("writes static fields");
        if (helpers.Count > 0) warnings.Add("calls " + string.Join(", ", helpers.Take(3)) + ", they get ported together with it");
        if (m.Body != null)
        {
            var open = m.Body.OpenBraceToken;
            var openLine = tree.GetLineSpan(open.Span).StartLinePosition.Line;
            var firstInside = m.Body.Statements.FirstOrDefault();
            var closeLine = tree.GetLineSpan(m.Body.CloseBraceToken.Span).StartLinePosition.Line;
            if ((firstInside != null && tree.GetLineSpan(firstInside.Span).StartLinePosition.Line == openLine) || closeLine == openLine)
                blockers.Add("its { doesn't end a line (put the body on its own lines)");
        }
        var span = tree.GetLineSpan(m.Span);
        int line = tree.GetLineSpan(m.Identifier.Span).StartLinePosition.Line + 1;
        int start = span.StartLinePosition.Line, end = span.EndLinePosition.Line;
        string source = string.Join("\n", lines[start..Math.Min(end + 1, lines.Length)]).TrimEnd();
        return new
        {
            @class = cls,
            owner = string.Join(".", chain),
            name,
            path = tree.FilePath,
            line,
            end_line = end + 1,
            @params = parms,
            returns,
            blockers,
            warnings,
            calls = helpers,
            source,
        };
    }

    static void Add(List<string> xs, string s) { if (!xs.Contains(s)) xs.Add(s); }
}
