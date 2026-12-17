// BenchSource sample: logs CPU, RAM and each watched process's CPU time,
// memory and share of the GPU's engines. The columns are read back by
// bench/lib/measure.cjs (see PROCESS_COLUMNS there).
//
// Some watched processes belong to another account: NVIDIA's capture
// container runs as SYSTEM, the desktop compositor as its own user. This
// account may not open them, so their CPU time comes from the "Process V2"
// performance counters, which anyone may read, and a column it can't read
// is left empty rather than ending the sampling.

using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

static partial class Program
{
    class Watched
    {
        public string Name;
        public int Pid;
        public Process Process;
        public List<PerformanceCounter> Engines = new List<PerformanceCounter>();
        public List<string> EngineTypes = new List<string>();
        public List<string> EngineInstances = new List<string>();
        // Engine types with an instance that could not be opened on the last
        // look: their cells are left empty until it can be.
        public HashSet<string> FailingTypes = new HashSet<string>();
        // Engine types with a counter added in this reading: its first value
        // would cover only the moment since it was opened, not the interval,
        // so their cells are left empty until the next reading.
        public HashSet<string> FreshTypes = new HashSet<string>();
        // Engine types with a counter that threw when read: a counter's next
        // good value would span every interval since its last good one, so
        // the following reading is left empty too.
        public HashSet<string> ReadFailedTypes = new HashSet<string>();
        public PerformanceCounter Cpu;
        public bool Gone;
        // Video memory: see SampleMore.cs.
        public List<PerformanceCounter> Memory = new List<PerformanceCounter>();
        public List<string> MemoryInstances = new List<string>();
        public bool MemoryFailing;
    }

    // Seconds of CPU the process has used, or "" if it can't be read.
    static string CpuSeconds(Watched w)
    {
        try { return w.Process.TotalProcessorTime.TotalSeconds.ToString("F4", Inv); }
        catch (Exception) { }
        try
        {
            // "% Processor Time" counts in 100 ns ticks; its raw value is the total.
            if (w.Cpu == null) w.Cpu = new PerformanceCounter("Process V2", "% Processor Time", w.Process.ProcessName + ":" + w.Pid, true);
            return (w.Cpu.RawValue / 1e7).ToString("F4", Inv);
        }
        catch (Exception) { return ""; }
    }

    static bool Exited(Watched w)
    {
        try { return w.Process.HasExited; }
        catch (Exception)
        {
            // Not allowed to ask the process itself: see whether it is still listed.
            try { Process.GetProcessById(w.Pid); return false; } catch (ArgumentException) { return true; }
        }
    }

    static string Mebibytes(Func<long> read)
    {
        try { return (read() / 1048576.0).ToString("F1", Inv); } catch (Exception) { return ""; }
    }

    static long FileTime(Native.FILETIME t) { return ((long)t.High << 32) | t.Low; }

    // The GPU Engine instance names, listed once per look for every watched
    // process; null if they can't be listed.
    static string[] EngineInstanceNames()
    {
        try { return new PerformanceCounterCategory("GPU Engine").GetInstanceNames(); }
        catch (Exception) { return null; }
    }

    // Brings the process's GPU engine counters in line with a listing: an
    // engine that is no longer listed is dropped (the process may go on on
    // another one), and one not yet watched is added once its counter has
    // been opened and read, so one that fails is tried again on a later
    // look, and a look that finds only some engines (say 3D before the
    // encoder is first used) doesn't stop later looks finding the rest.
    static void FindEngines(Watched w, string[] instances)
    {
        if (instances == null) return;
        HashSet<string> listed = new HashSet<string>(instances);
        for (int i = w.Engines.Count - 1; i >= 0; i--)
        {
            if (listed.Contains(w.EngineInstances[i])) continue;
            // Its share of this interval can no longer be read: the type is
            // left empty in this reading rather than summed without it.
            w.FreshTypes.Add(w.EngineTypes[i]);
            w.Engines[i].Dispose();
            w.Engines.RemoveAt(i);
            w.EngineTypes.RemoveAt(i);
            w.EngineInstances.RemoveAt(i);
        }
        string prefix = "pid_" + w.Pid + "_";
        // A type that couldn't be read on the last look wasn't read over
        // this interval either, whatever this look finds.
        w.FreshTypes.UnionWith(w.FailingTypes);
        w.FailingTypes.Clear();
        foreach (string instance in instances)
        {
            if (!instance.StartsWith(prefix) || w.EngineInstances.Contains(instance)) continue;
            int at = instance.IndexOf("engtype_");
            if (at < 0) continue;
            try
            {
                PerformanceCounter counter = new PerformanceCounter("GPU Engine", "Utilization Percentage", instance, true);
                counter.NextValue();
                w.Engines.Add(counter);
                w.EngineTypes.Add(instance.Substring(at + 8));
                w.EngineInstances.Add(instance);
                w.FreshTypes.Add(instance.Substring(at + 8));
            }
            catch (Exception) { w.FailingTypes.Add(instance.Substring(at + 8)); }
        }
    }

    static int Sample(Dictionary<string, List<string>> options)
    {
        string outFile = Text(options, "out", null);
        int interval = Number(options, "interval-ms", 1000);
        int seconds = Number(options, "seconds", 600);
        if (outFile == null) throw new BenchError("sample needs --out");
        List<Watched> watched = new List<Watched>();
        string[] firstListing = options.ContainsKey("pid") ? EngineInstanceNames() : null;
        string[] firstMemory = options.ContainsKey("pid") ? MemoryInstanceNames() : null;
        if (options.ContainsKey("pid"))
        {
            foreach (string spec in options["pid"])
            {
                string[] parts = spec.Split('=');
                Watched w = new Watched();
                w.Name = parts[0];
                w.Pid = int.Parse(parts[1], Inv);
                // A process that has already exited (Instant Replay's may, in
                // the seconds after it was found) leaves its cells empty; the
                // system's columns and the other processes are still sampled.
                try { w.Process = Process.GetProcessById(w.Pid); }
                catch (ArgumentException) { w.Gone = true; Console.Error.WriteLine("sample: process " + w.Pid + " (" + w.Name + ") has exited; its columns are left empty"); }
                if (!w.Gone) { FindEngines(w, firstListing); FindMemory(w, firstMemory); }
                watched.Add(w);
            }
        }
        using (StreamWriter file = new StreamWriter(outFile))
        {
            StringBuilder header = new StringBuilder("utcMs,systemCpuPct,availableMiB");
            foreach (Watched w in watched)
                header.Append(',').Append(w.Name).Append("CpuSec,").Append(w.Name).Append("WorkingMiB,").Append(w.Name).Append("PrivateMiB,")
                    .Append(w.Name).Append("Gpu3dPct,").Append(w.Name).Append("GpuEncodePct,").Append(w.Name).Append("GpuCopyPct,")
                    .Append(w.Name).Append("GpuDedicatedMiB");
            file.WriteLine(header);
            string processesFile = Text(options, "processes", null);
            if (processesFile != null) StartProcessSampling(processesFile);
            Native.FILETIME idle, kernel, user;
            Native.GetSystemTimes(out idle, out kernel, out user);
            long lastIdle = FileTime(idle), lastTotal = FileTime(kernel) + FileTime(user);
            Stopwatch clock = Stopwatch.StartNew();
            int tick = 0;
            while (clock.Elapsed.TotalSeconds < seconds)
            {
                tick++;
                long due = (long)tick * interval - clock.ElapsedMilliseconds;
                if (due > 0) Thread.Sleep((int)due);
                Native.GetSystemTimes(out idle, out kernel, out user);
                long nowIdle = FileTime(idle), nowTotal = FileTime(kernel) + FileTime(user);
                double cpu = nowTotal == lastTotal ? 0 : 100.0 * (1 - (double)(nowIdle - lastIdle) / (nowTotal - lastTotal));
                lastIdle = nowIdle; lastTotal = nowTotal;
                Native.MEMORYSTATUSEX memory = new Native.MEMORYSTATUSEX();
                memory.Length = (uint)Marshal.SizeOf(typeof(Native.MEMORYSTATUSEX));
                Native.GlobalMemoryStatusEx(ref memory);
                StringBuilder row = new StringBuilder();
                row.Append(((DateTime.UtcNow - new DateTime(1970, 1, 1)).TotalMilliseconds).ToString("F0", Inv)).Append(',')
                    .Append(cpu.ToString("F2", Inv)).Append(',').Append((memory.AvailPhys / 1048576.0).ToString("F0", Inv));
                // Engines appear once a process first uses them, and may be
                // replaced: one listing every 5 readings serves every process.
                string[] listing = tick % 5 == 1 && watched.Count > 0 ? EngineInstanceNames() : null;
                string[] memoryListing = tick % 5 == 1 && watched.Count > 0 ? MemoryInstanceNames() : null;
                foreach (Watched w in watched)
                {
                    // A process that has exited leaves its cells empty; the
                    // system's columns and the other processes go on.
                    if (w.Gone || Exited(w)) { w.Gone = true; row.Append(",,,,,,,"); continue; }
                    w.Process.Refresh();
                    w.FreshTypes.Clear();
                    w.FreshTypes.UnionWith(w.ReadFailedTypes);
                    w.ReadFailedTypes.Clear();
                    FindEngines(w, listing);
                    FindMemory(w, memoryListing);
                    // An engine type whose counter could not be read is left
                    // empty, not written as zero.
                    double threeD = 0, encode = 0, copyEngine = 0;
                    bool threeDFailed = w.FailingTypes.Contains("3D") || w.FreshTypes.Contains("3D");
                    bool encodeFailed = w.FailingTypes.Contains("VideoEncode") || w.FreshTypes.Contains("VideoEncode");
                    bool copyFailed = w.FailingTypes.Contains("Copy") || w.FreshTypes.Contains("Copy");
                    for (int i = 0; i < w.Engines.Count; i++)
                    {
                        string type = w.EngineTypes[i];
                        float value;
                        try { value = w.Engines[i].NextValue(); }
                        catch (Exception)
                        {
                            w.ReadFailedTypes.Add(type);
                            if (type == "3D") threeDFailed = true;
                            else if (type == "VideoEncode") encodeFailed = true;
                            else if (type == "Copy") copyFailed = true;
                            continue;
                        }
                        if (type == "3D") threeD += value;
                        else if (type == "VideoEncode") encode += value;
                        else if (type == "Copy") copyEngine += value;
                    }
                    bool none = w.Engines.Count == 0;
                    Process p = w.Process;
                    row.Append(',').Append(CpuSeconds(w))
                        .Append(',').Append(Mebibytes(() => p.WorkingSet64))
                        .Append(',').Append(Mebibytes(() => p.PrivateMemorySize64))
                        .Append(',').Append(none || threeDFailed ? "" : threeD.ToString("F2", Inv))
                        .Append(',').Append(none || encodeFailed ? "" : encode.ToString("F2", Inv))
                        .Append(',').Append(none || copyFailed ? "" : copyEngine.ToString("F2", Inv))
                        .Append(',').Append(DedicatedMiB(w));
                }
                file.WriteLine(row);
                file.Flush();
            }
        }
        return 0;
    }
}
