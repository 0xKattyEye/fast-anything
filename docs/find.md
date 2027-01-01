# Find and explain

```sh
fast find -- node bench.mjs
```

`find` copies your project, runs the command and lists each problem with its file, line, share of the run, evidence, certainty and what to try. Use a command that ends by itself, uses the same input every time and prints a result. Only the most expensive problems are listed.

## Causes

| Name | Meaning |
|---|---|
| Nested loop, Repeated search | Work inside a loop grows fast, such as searching a list again and again |
| CPU time | A function costs time and no specific pattern was found |
| Repeated inputs | A function is called again with the same arguments |
| N+1 requests, Repeated I/O | One request per item, or the same read again |
| Serial waits, Await inside a loop | Waits that may be able to overlap |
| Polling, Idle wait, Waiting | Time spent sleeping or waiting |
| Lock wait | Waiting for a lock |
| Built again each time | An object such as a formatter or a pattern is made for every item |
| Top level | Time spent in a file outside any function |
| Startup, Loading modules | Slow imports and start-up |
| Allocations, Garbage collection | Many short-lived objects |
| Starting and ending the runtime | The command is very short, so give it more work |

Other names describe a pattern in a loop, such as sorting, copying or building strings.

How sure it is: **measured** means counted during the run. **Likely** means the time is measured and the cause is read from the code. **Unknown** means only the place is known. The advice is a hint, not a promise.

## Explain

`fast explain 2` or `fast explain src/store.py::load` shows the lines, the callers and callees, the time lost, the best possible gain, what to try and what must stay the same. It runs nothing and uses the latest saved run.

If a heavy computation in an interpreted language takes at least half of the run, the answer can ask whether you want to keep the language or prepare a port to Rust. It is only a question.

## Resources and memory

```sh
fast find --resources -- node bench.mjs
```

This runs the command several times and reports the median and range of elapsed time, peak memory, CPU time, disk reads and writes, and GPU time and video memory where readable. `--memory` also names the functions that allocate the most.

- Peak memory counts the command and what it starts. Peak RAM (direct) is the command alone.
- On Windows, I/O counts files, pipes, devices and network of all the processes. On Linux it counts storage blocks, so cached reads can show as zero. Other systems have no I/O numbers. Compare runs from the same system only.
- GPU counters exist on Windows and Linux, not on macOS. They follow the program you start, so start the GPU program directly. A missing reading means unknown, not zero.

## Growth with input size

```sh
fast find --sizes 1000,2000,4000 -- node bench.mjs {n}
```

`{n}` is replaced by each size. Fast Anything fits how the whole run and each function grow, such as linear or quadratic, with a range. It says "unclear" when the range is too wide. Three sizes are rough, so add one or two, and keep the smallest size big enough to be measured.

## Memory leaks

```sh
fast find --leaks --focus app.mjs::processRequest --inputs cases.json
```

For a Node.js or Python function. `cases.json` is a list of argument lists, such as `[[73], [91]]`. Two fresh processes each warm up and then run ten batches, and memory is read after garbage collection. A leak is reported when it keeps growing in both, with the lines that allocated it.

You can also keep the target in `fast-leaks.json` and run `fast find --leaks`:

```json
{ "file": "app.mjs", "name": "processRequest", "inputs": [[73], [91]], "iterations": 4 }
```

With `--scenario fast-service.json` the check repeats the requests of a service. `--resident` reads the memory the system counts for the server process. An empty list of lines does not mean there is no leak, and a growing cache can be intended.

## Services

```sh
fast find --scenario fast-service.json
```

Fast Anything starts your server, waits until it is ready, sends the requests, checks every answer and reports the median and 95th percentile per request and the throughput. The file is described in [configuration](configuration.md#fast-servicejson). The server must listen on your computer. **The timed requests run against a server started in your project folder, not in a copy. Whatever it writes stays**, so use test data.
