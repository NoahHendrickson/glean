// The benchmark's source: a full-screen D3D11 window that shows the
// deterministic scene from bench/lib/scene.cjs, plus the small Windows
// helpers the runner needs. A lab tool: never shipped, never run by Reverie.
//
// Written for the C# 5 compiler that ships inside Windows
// (Microsoft.NET\Framework64\v4.0.30319\csc.exe), so the benchmark needs
// no toolchain installed. bench/lib/source.cjs compiles every .cs file in
// this folder into one program:
//
//   BenchSource play     show the scene, log every present, post Reverie's tray commands on schedule  (Play.cs)
//   BenchSource sample   log CPU, RAM and per-process GPU engine use and video memory (Sample.cs, SampleMore.cs)
//   BenchSource tray     post one command to a running Reverie's tray window
//   BenchSource info     print the display mode and what else holds the desktop
//   BenchSource markers  print one frame's marker bits, for the self-test                           (Markers.cs)
//   BenchSource front    try taking the foreground with a small window                              (Foreground.cs)
//
// What the frames are made of is in bench/lib/scene.cjs. The player only
// copies rectangles (CopySubresourceRegion copies bits), so every frame on
// screen is known exactly and can be rebuilt as a reference.

using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.Runtime.InteropServices;
using System.Text;

static partial class Program
{
    static readonly CultureInfo Inv = CultureInfo.InvariantCulture;

    [MTAThread]
    static int Main(string[] args)
    {
        try
        {
            if (args.Length == 0) throw new BenchError("Usage: BenchSource play|sample|tray|info|markers|front [--option value]...");
            Dictionary<string, List<string>> options = Parse(args);
            switch (args[0])
            {
                case "play": return Play(options);
                case "sample": return Sample(options);
                case "tray": return Tray(options);
                case "info": return Info();
                case "markers": return Markers(options);
                case "front": return Front(options);
                default: throw new BenchError("Unknown command " + args[0]);
            }
        }
        catch (BenchError e)
        {
            Console.Error.WriteLine(e.Message);
            return 1;
        }
    }

    static Dictionary<string, List<string>> Parse(string[] args)
    {
        Dictionary<string, List<string>> options = new Dictionary<string, List<string>>();
        for (int i = 1; i + 1 < args.Length; i += 2)
        {
            if (!args[i].StartsWith("--")) throw new BenchError("Expected an option, got " + args[i]);
            string key = args[i].Substring(2);
            if (!options.ContainsKey(key)) options[key] = new List<string>();
            options[key].Add(args[i + 1]);
        }
        return options;
    }

    static string Text(Dictionary<string, List<string>> options, string key, string fallback)
    {
        return options.ContainsKey(key) ? options[key][0] : fallback;
    }

    static int Number(Dictionary<string, List<string>> options, string key, int fallback)
    {
        return options.ContainsKey(key) ? int.Parse(options[key][0], Inv) : fallback;
    }

    static long NowHns()
    {
        return (long)((decimal)Stopwatch.GetTimestamp() * 10000000 / Stopwatch.Frequency);
    }

    static string Quote(string text)
    {
        StringBuilder s = new StringBuilder("\"");
        foreach (char c in text ?? "")
        {
            if (c == '"' || c == '\\') s.Append('\\').Append(c);
            else if (c < 32) s.Append("\\u").Append(((int)c).ToString("x4"));
            else s.Append(c);
        }
        return s.Append('"').ToString();
    }

    static string Json(bool value)
    {
        return value ? "true" : "false";
    }

    // Width, height and refresh rate of the primary display.
    static int[] DisplayMode()
    {
        IntPtr mode = Marshal.AllocHGlobal(220);
        for (int i = 0; i < 220; i++) Marshal.WriteByte(mode, i, 0);
        Marshal.WriteInt16(mode, 68, 220);
        bool ok = Native.EnumDisplaySettingsW(null, -1, mode);
        int[] result = { Marshal.ReadInt32(mode, 172), Marshal.ReadInt32(mode, 176), Marshal.ReadInt32(mode, 184) };
        Marshal.FreeHGlobal(mode);
        if (!ok) throw new BenchError("Could not read the primary display's mode");
        return result;
    }

    // ---- Reverie's tray ---------------------------------------------------------

    static IntPtr ReverieTray(uint pid)
    {
        IntPtr window = IntPtr.Zero;
        while ((window = Native.FindWindowExW(IntPtr.Zero, window, "reverie_tray", null)) != IntPtr.Zero)
        {
            uint owner;
            Native.GetWindowThreadProcessId(window, out owner);
            if (owner == pid) return window;
        }
        return IntPtr.Zero;
    }

    static int TrayCommand(string name)
    {
        switch (name)
        {
            case "save": return 1;
            case "pause": return 3;
            case "exit": return 7;
            case "record": return 8;
            default: throw new BenchError("Unknown tray command " + name);
        }
    }

    static int Tray(Dictionary<string, List<string>> options)
    {
        uint pid = (uint)Number(options, "pid", 0);
        IntPtr window = ReverieTray(pid);
        if (window == IntPtr.Zero) throw new BenchError("Reverie's tray window was not found for process " + pid);
        int command = TrayCommand(Text(options, "cmd", ""));
        if (!Native.PostMessageW(window, Native.WM_COMMAND, (IntPtr)command, IntPtr.Zero)) throw new BenchError("The tray command was not accepted");
        Console.WriteLine("{\"posted\": true}");
        return 0;
    }

    // ---- info -------------------------------------------------------------------

    static int Info()
    {
        int[] mode = DisplayMode();
        IntPtr front = Native.GetForegroundWindow();
        StringBuilder title = new StringBuilder(256), kind = new StringBuilder(256);
        Native.GetWindowTextW(front, title, 256);
        Native.GetClassNameW(front, kind, 256);
        uint frontPid;
        Native.GetWindowThreadProcessId(front, out frontPid);
        Native.RECT rect;
        Native.GetWindowRect(front, out rect);
        bool fullscreen = rect.Left <= 0 && rect.Top <= 0 && rect.Right >= mode[0] && rect.Bottom >= mode[1];
        Native.LASTINPUTINFO input = new Native.LASTINPUTINFO();
        input.Size = 8;
        Native.GetLastInputInfo(ref input);
        double idle = (Native.GetTickCount() - input.Time) / 1000.0;
        StringBuilder trays = new StringBuilder();
        IntPtr window = IntPtr.Zero;
        while ((window = Native.FindWindowExW(IntPtr.Zero, window, "reverie_tray", null)) != IntPtr.Zero)
        {
            uint owner;
            Native.GetWindowThreadProcessId(window, out owner);
            trays.Append(trays.Length == 0 ? "" : ", ").Append(owner);
        }
        Console.WriteLine("{\"display\": {\"width\": " + mode[0] + ", \"height\": " + mode[1] + ", \"hz\": " + mode[2] + "}, \"idleSeconds\": " +
            idle.ToString("F1", Inv) + ", \"foreground\": {\"title\": " + Quote(title.ToString()) + ", \"class\": " + Quote(kind.ToString()) +
            ", \"pid\": " + frontPid + ", \"fullscreen\": " + Json(fullscreen) + "}, \"reverieTrayPids\": [" + trays + "]}");
        return 0;
    }
}
