// BenchSource sample, continued: two readings added after the 0.5.2
// comparison with NVIDIA, kept apart from Sample.cs.
//
// - The video memory each watched process has in use, from the "GPU Process
//   Memory" counters ("Dedicated Usage"), beside the card's total that
//   nvidia-smi gives. The total moves with every other program.
// - Every process's CPU time, in a file of its own (--processes), so that
//   added system CPU can be put down to the process that used it.

using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Text;
using System.Threading;

static partial class Program
{
    // How often every process's CPU time is written. Reading them all takes
    // a few milliseconds once the counters are open.
    const int ProcessesIntervalMs = 2000;

    // The "GPU Process Memory" instance names, or null if they can't be listed.
    static string[] MemoryInstanceNames()
    {
        try { return new PerformanceCounterCategory("GPU Process Memory").GetInstanceNames(); }
        catch (Exception) { return null; }
    }

    // Brings the process's video memory counters in line with a listing:
    // one per adapter it uses ("pid_<pid>_luid_..."). One that is no longer
    // listed is dropped; one that can't be opened is tried on the next look,
    // and until then the process's total is left empty, not given without it.
    static void FindMemory(Watched w, string[] instances)
    {
        if (instances == null) return;
        w.MemoryFailing = false;
        HashSet<string> listed = new HashSet<string>(instances);
        for (int i = w.Memory.Count - 1; i >= 0; i--)
        {
            if (listed.Contains(w.MemoryInstances[i])) continue;
            w.Memory[i].Dispose();
            w.Memory.RemoveAt(i);
            w.MemoryInstances.RemoveAt(i);
        }
        string prefix = "pid_" + w.Pid + "_";
        foreach (string instance in instances)
        {
            if (!instance.StartsWith(prefix) || w.MemoryInstances.Contains(instance)) continue;
            try
            {
                PerformanceCounter counter = new PerformanceCounter("GPU Process Memory", "Dedicated Usage", instance, true);
                // Read once, so that one that can't be read isn't added.
                long bytes = counter.RawValue;
                w.Memory.Add(counter);
                w.MemoryInstances.Add(instance);
            }
            catch (Exception) { w.MemoryFailing = true; }
        }
    }

    // The process's video memory in MiB over every adapter, or "" when none
    // was found or one could not be opened or read: unknown, not zero.
    static string DedicatedMiB(Watched w)
    {
        if (w.Memory.Count == 0 || w.MemoryFailing) return "";
        long bytes = 0;
        try { foreach (PerformanceCounter counter in w.Memory) bytes += counter.RawValue; }
        catch (Exception) { return ""; }
        return (bytes / 1048576.0).ToString("F1", Inv);
    }

    static string UtcMs()
    {
        return ((DateTime.UtcNow - new DateTime(1970, 1, 1)).TotalMilliseconds).ToString("F0", Inv);
    }

    // The sum of a counter's raw values over the numbered processors, in
    // seconds: the counter counts 100 ns ticks.
    static double ProcessorSeconds(InstanceDataCollectionCollection data, string counter)
    {
        long ticks = 0;
        foreach (InstanceData d in data[counter].Values)
            if (d.InstanceName != "_Total") ticks += d.RawValue;
        return ticks / 1e7;
    }

    // Writes every process's CPU time every ProcessesIntervalMs, as rows of
    // "utcMs,pid,started,cpuSec,name" (the name last: it may hold a comma).
    // "started" is the raw "Elapsed Time" value, which holds the process's
    // start and never changes: with the pid it tells a process from a later
    // one that was given the same pid. The
    // "Process V2" counters are used because anyone may read them, for
    // processes of every account. Interrupt and DPC time, which no process
    // is charged with, are written as "(interrupts)" and "(DPCs)", pid -1.
    // Runs on a thread of its own: the first read of a category can take
    // seconds, and must not delay the main readings.
    static void SampleProcesses(string outFile)
    {
        try
        {
            using (StreamWriter file = new StreamWriter(outFile))
            {
                file.WriteLine("utcMs,pid,started,cpuSec,name");
                file.Flush();
                PerformanceCounterCategory processes = new PerformanceCounterCategory("Process V2");
                PerformanceCounterCategory processors = new PerformanceCounterCategory("Processor");
                // The first reads are the slow ones: done once and dropped,
                // so that each row's time is the time of its reading.
                processes.ReadCategory();
                processors.ReadCategory();
                Stopwatch clock = Stopwatch.StartNew();
                int tick = 0;
                while (true)
                {
                    StringBuilder rows = new StringBuilder();
                    try
                    {
                        string now = UtcMs();
                        InstanceDataCollectionCollection data = processes.ReadCategory();
                        InstanceDataCollection starts = data["Elapsed Time"];
                        foreach (InstanceData d in data["% Processor Time"].Values)
                        {
                            // "name:pid"; the total, "_Total", has no pid.
                            string instance = d.InstanceName;
                            int at = instance.LastIndexOf(':');
                            int pid;
                            if (at <= 0 || !int.TryParse(instance.Substring(at + 1), System.Globalization.NumberStyles.Integer, Inv, out pid)) continue;
                            string name = instance.Substring(0, at);
                            // The idle process, pid 0, is time no process used.
                            if (pid == 0) continue;
                            InstanceData start = starts == null ? null : starts[instance];
                            rows.Append(now).Append(',').Append(pid.ToString(Inv)).Append(',')
                                .Append(start == null ? "" : start.RawValue.ToString(Inv)).Append(',')
                                .Append((d.RawValue / 1e7).ToString("F4", Inv)).Append(',').Append(name).Append('\n');
                        }
                        InstanceDataCollectionCollection cpus = processors.ReadCategory();
                        rows.Append(now).Append(",-1,0,").Append(ProcessorSeconds(cpus, "% Interrupt Time").ToString("F4", Inv)).Append(",(interrupts)\n");
                        rows.Append(now).Append(",-1,0,").Append(ProcessorSeconds(cpus, "% DPC Time").ToString("F4", Inv)).Append(",(DPCs)\n");
                    }
                    // A reading that fails leaves a gap; the next one goes on.
                    catch (Exception) { rows.Clear(); }
                    file.Write(rows.ToString());
                    file.Flush();
                    tick++;
                    long due = (long)tick * ProcessesIntervalMs - clock.ElapsedMilliseconds;
                    if (due > 0) Thread.Sleep((int)due);
                }
            }
        }
        // An exception on this thread would end the whole sampler; this file
        // is left as far as it got instead.
        catch (Exception error) { Console.Error.WriteLine("sample: every process's CPU: " + error.Message); }
    }

    static void StartProcessSampling(string outFile)
    {
        Thread thread = new Thread(() => SampleProcesses(outFile));
        thread.IsBackground = true;
        thread.Start();
    }
}
