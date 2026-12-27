# Extensions over GNU

Though the main goal of the project is compatibility, uutils supports a few features that are not supported by GNU AWK (gawk onwards). We take care not to introduce features that are incompatible with gawk, and these are disabled by the CLI options `--gnu-strict`, `-c`/`--traditional`, and `-P`/`--posix`. Below is a list of uutils awk extensions.

## Concurrent code execution (WIP)

AWK programs are often very I/O-heavy, spending otherwise most of their CPU work on regex matching and other search routines. Given the architecture of our interpreter, it is quite easy to support some form of single-threaded concurrency, so you can split your work into multiple workers efficiently. This way, users can allow the next record to be processed while the previous ones still have pending work.

This is a colorless concurrency model (that is, no `async`/`await`) since we own all I/O; the gist of it is that calling a function with the `@concurrent` decorator spawns it and interleaves I/O work with its code cooperatively. This is essentially single-threaded goroutines, but more lightweight than green threads and focused on allowing code to run while expensive I/O happens in the background (file read/writes, process spawning and IPC, gawkinet network sockets, etc.). We also support task joining to get its return value, as well as task yielding to avoid starvation on CPU-heavy awk code (whatever that is).

Syntax snippet (note that we only support I/O through print and printf statements at the moment):

```awk
function nyaa(foo, out, cb,    buf) {
    "echo " foo | getline buf
    SYMTAB[out] = buf # out parameter
    @cb(buf) # callbacks
}

{
    # work...
    @concurrent nyaa("meow :3", "myvar", "my_callback")
    task2 = @concurrent nyaa("meow >:3", "myvar2", "my_callback")
    # etc.
    print join(task2), myvar2 # prints its return value & the out parameter
    # etc.
}

function my_callback(res) {
    yield() # example of yield usage
    print res
}

END {
    print myvar
}
```

This allows some interesting patterns to be expressed as tasks, like:

- Streaming per-record I/O overlap (fire-and-forget):
  ```awk
  /ERROR/ { @concurrent send_or_enrich($1, $4) }
  ```
- Fan-out across records, implicitly `join()`ing all tasks on END:
  ```awk
  { tasks[NR] = @concurrent query($1) }
  END { for (i = 1; i <= NR; i++) print join(tasks[i]) }
  ```
- Bounded sliding-window concurrency via arrays (we have backpressure at home):
  ```awk
  {
      if (NR > 64) { handle(join(q[NR - 64])); delete q[NR - 64] }
      q[NR] = @concurrent query($1)
  }

  END { for (i in q) handle(join(q[i])) }
  ```

Open design question: For program coherence, supporting `next`/`nextfile` inside tasks seems quite footgunny, but I don't have particularly strong feelings against it. I also have no idea how to disallow/warn against this without introducing coloring or statically analyzing functions, and doubt it's worth the effort tbh. But, I'm open to doing static analysis at call time when running on `--lint`.

## Stable sorting (WIP)

Both POSIX awk and gawk use unstable sorting routines; i.e., when sorting arrays with `asort()` or `asorti()` functions, or traversing them with `for (i in array)` constructs when `PROCINFO["sorted_in"]` is set, the order of two values that compare equally is left unspecified. uutils awk allows switching the sorting algorithm to a stable, albeit slightly slower and requiring auxiliary memory, one; this orders equally comparing elements in their order of appearance. The feature can be toggled by setting `PROCINFO["sorted_stable"]` to a value, and undone by deleting it:

```awk
PROCINFO["sorted_stable"] = 1 # sort `my_array` with stable sorting
asort(my_array)
delete PROCINFO["sorted_stable"] # optional: switch back to unstable sorting
```

## Arbitrary-precision integers and floats (WIP)

While gawk currently supports the feature, maintainers have described it as being "on parole", and possibly removed in the future. uutils awk will continue supporting this feature once implemented.
