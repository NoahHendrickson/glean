// The benchmark's source: a full-screen D3D11 window that shows the
// deterministic scene from bench/lib/scene.cjs, plus the small Windows
// helpers the runner needs. A lab tool: never shipped, never run by glean.
//
// Written for the C# 5 compiler that ships inside Windows
// (Microsoft.NET\Framework64\v4.0.30319\csc.exe), so the benchmark needs
// no toolchain installed. Hence the hand-rolled COM calls.
//
//   BenchSource play    show the scene, log every present, post glean's tray commands on schedule
//   BenchSource sample  log CPU, RAM and per-process GPU engine use once a second
//   BenchSource tray    post one command to a running glean's tray window
//   BenchSource info    print the display mode and what else holds the desktop
//
// What the frames are made of is in bench/lib/scene.cjs. The player only
// copies rectangles (CopySubresourceRegion copies bits), so every frame on
// screen is known exactly and can be rebuilt as a reference.

using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

static class Native
{
    [StructLayout(LayoutKind.Sequential)]
    public struct POINT { public int X, Y; }

    [StructLayout(LayoutKind.Sequential)]
    public struct MSG { public IntPtr Hwnd; public uint Message; public IntPtr WParam; public IntPtr LParam; public uint Time; public POINT Point; }

    [StructLayout(LayoutKind.Sequential)]
    public struct RECT { public int Left, Top, Right, Bottom; }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    public struct WNDCLASSEX
    {
        public uint Size; public uint Style; public IntPtr WndProc; public int ClsExtra; public int WndExtra;
        public IntPtr Instance; public IntPtr Icon; public IntPtr Cursor; public IntPtr Background;
        public string MenuName; public string ClassName; public IntPtr IconSm;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct LASTINPUTINFO { public uint Size; public uint Time; }

    [StructLayout(LayoutKind.Sequential)]
    public struct FILETIME { public uint Low, High; }

    [StructLayout(LayoutKind.Sequential)]
    public struct MEMORYSTATUSEX
    {
        public uint Length; public uint MemoryLoad; public ulong TotalPhys; public ulong AvailPhys;
        public ulong TotalPageFile; public ulong AvailPageFile; public ulong TotalVirtual; public ulong AvailVirtual; public ulong AvailExtended;
    }

    public delegate IntPtr WndProc(IntPtr hwnd, uint message, IntPtr wparam, IntPtr lparam);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)] public static extern ushort RegisterClassExW(ref WNDCLASSEX wc);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    public static extern IntPtr CreateWindowExW(uint exStyle, string className, string title, uint style, int x, int y, int w, int h, IntPtr parent, IntPtr menu, IntPtr instance, IntPtr param);
    [DllImport("user32.dll")] public static extern IntPtr DefWindowProcW(IntPtr hwnd, uint message, IntPtr wparam, IntPtr lparam);
    [DllImport("user32.dll")] public static extern bool PeekMessageW(out MSG msg, IntPtr hwnd, uint min, uint max, uint remove);
    [DllImport("user32.dll")] public static extern IntPtr DispatchMessageW(ref MSG msg);
    [DllImport("user32.dll")] public static extern bool TranslateMessage(ref MSG msg);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hwnd, int command);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern IntPtr WindowFromPoint(POINT point);
    [DllImport("user32.dll")] public static extern IntPtr SetCursor(IntPtr cursor);
    [DllImport("user32.dll")] public static extern bool DestroyWindow(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr context);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern bool EnumDisplaySettingsW(string device, int mode, IntPtr devMode);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindowExW(IntPtr parent, IntPtr after, string className, string title);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr hwnd, uint message, IntPtr wparam, IntPtr lparam);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr hwnd, StringBuilder text, int max);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassNameW(IntPtr hwnd, StringBuilder text, int max);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd, out RECT rect);
    [DllImport("user32.dll")] public static extern bool GetLastInputInfo(ref LASTINPUTINFO info);
    [DllImport("kernel32.dll")] public static extern IntPtr GetModuleHandleW(IntPtr name);
    [DllImport("kernel32.dll")] public static extern uint GetTickCount();
    [DllImport("kernel32.dll")] public static extern bool GetSystemTimes(out FILETIME idle, out FILETIME kernel, out FILETIME user);
    [DllImport("kernel32.dll")] public static extern bool GlobalMemoryStatusEx(ref MEMORYSTATUSEX status);
    [DllImport("winmm.dll")] public static extern uint timeBeginPeriod(uint ms);

    public const uint WM_CLOSE = 0x10, WM_SETCURSOR = 0x20, WM_KEYDOWN = 0x100, WM_COMMAND = 0x111;
    public const uint WS_POPUP = 0x80000000;
}

// Just enough of D3D11 and DXGI, called through each object's vtable.
static class Gfx
{
    [StructLayout(LayoutKind.Sequential)]
    public struct SwapChainDesc
    {
        public uint Width, Height, RefreshNumerator, RefreshDenominator; public int Format, ScanlineOrdering, Scaling;
        public uint SampleCount, SampleQuality; public uint BufferUsage; public uint BufferCount;
        public IntPtr OutputWindow; public int Windowed; public int SwapEffect; public uint Flags;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct Texture2DDesc
    {
        public uint Width, Height, MipLevels, ArraySize; public int Format; public uint SampleCount, SampleQuality;
        public int Usage; public uint BindFlags, CpuAccessFlags, MiscFlags;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct SubresourceData { public IntPtr Memory; public uint Pitch; public uint SlicePitch; }

    [StructLayout(LayoutKind.Sequential)]
    public struct Box { public uint Left, Top, Front, Right, Bottom, Back; }

    [StructLayout(LayoutKind.Sequential)]
    public struct Viewport { public float X, Y, Width, Height, MinDepth, MaxDepth; }

    [DllImport("d3d11.dll")]
    public static extern int D3D11CreateDeviceAndSwapChain(IntPtr adapter, int driverType, IntPtr software, uint flags, IntPtr levels, uint levelCount,
        uint sdkVersion, ref SwapChainDesc desc, out IntPtr swapChain, out IntPtr device, out int level, out IntPtr context);
    [DllImport("dxgi.dll")] public static extern int CreateDXGIFactory1(ref Guid iid, out IntPtr factory);
    [DllImport("d3dcompiler_47.dll", CharSet = CharSet.Ansi)]
    public static extern int D3DCompile(byte[] source, UIntPtr length, string name, IntPtr defines, IntPtr include, string entry, string target,
        uint flags1, uint flags2, out IntPtr code, out IntPtr errors);

    [UnmanagedFunctionPointer(CallingConvention.StdCall)] public delegate int QueryInterfaceFn(IntPtr self, ref Guid iid, out IntPtr result);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)] public delegate int EnumFn(IntPtr self, uint index, out IntPtr item);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)] public delegate int GetDescFn(IntPtr self, IntPtr desc);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)] public delegate int PresentFn(IntPtr self, uint sync, uint flags);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)] public delegate int GetBufferFn(IntPtr self, uint index, ref Guid iid, out IntPtr surface);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)] public delegate int SetLatencyFn(IntPtr self, uint frames);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)] public delegate int CreateTextureFn(IntPtr self, ref Texture2DDesc desc, IntPtr initial, out IntPtr texture);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)] public delegate int CreateViewFn(IntPtr self, IntPtr resource, IntPtr desc, out IntPtr view);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)] public delegate int CreateShaderFn(IntPtr self, IntPtr code, UIntPtr length, IntPtr linkage, out IntPtr shader);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)] public delegate void SetShaderFn(IntPtr self, IntPtr shader, IntPtr instances, uint count);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)] public delegate void DrawFn(IntPtr self, uint vertices, uint start);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)] public delegate void TopologyFn(IntPtr self, int topology);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)] public delegate void SetTargetsFn(IntPtr self, uint count, ref IntPtr views, IntPtr depth);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)] public delegate void SetViewportsFn(IntPtr self, uint count, ref Viewport viewport);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    public delegate void CopyRegionFn(IntPtr self, IntPtr dst, uint dstSub, uint x, uint y, uint z, IntPtr src, uint srcSub, ref Box box);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)] public delegate IntPtr BlobPointerFn(IntPtr self);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)] public delegate UIntPtr BlobSizeFn(IntPtr self);

    public static T Method<T>(IntPtr obj, int slot) where T : class
    {
        IntPtr table = Marshal.ReadIntPtr(obj);
        return (T)(object)Marshal.GetDelegateForFunctionPointer(Marshal.ReadIntPtr(table, slot * IntPtr.Size), typeof(T));
    }

    public static void Check(int hr, string what)
    {
        if (hr < 0) throw new BenchError(what + " failed: HRESULT 0x" + hr.ToString("X8"));
    }

    public static IntPtr Query(IntPtr obj, Guid iid, string what)
    {
        IntPtr result;
        Check(Method<QueryInterfaceFn>(obj, 0)(obj, ref iid, out result), what);
        return result;
    }
}

// WASAPI, through ordinary COM interop.
[ComImport, Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")]
class MMDeviceEnumeratorClass { }

[ComImport, Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMMDeviceEnumerator
{
    [PreserveSig] int EnumAudioEndpoints(int flow, int mask, out IntPtr devices);
    [PreserveSig] int GetDefaultAudioEndpoint(int flow, int role, out IMMDevice device);
}

[ComImport, Guid("D666063F-1587-4E43-81F1-B948E807363F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMMDevice
{
    [PreserveSig] int Activate(ref Guid iid, int context, IntPtr parameters, [MarshalAs(UnmanagedType.IUnknown)] out object result);
    [PreserveSig] int OpenPropertyStore(int access, out IntPtr store);
    [PreserveSig] int GetId([MarshalAs(UnmanagedType.LPWStr)] out string id);
}

[ComImport, Guid("1CB9AD4C-DBFA-4C32-B178-C2F568A703B2"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IAudioClient
{
    [PreserveSig] int Initialize(int shareMode, uint flags, long bufferDuration, long periodicity, IntPtr format, IntPtr session);
    [PreserveSig] int GetBufferSize(out uint frames);
    [PreserveSig] int GetStreamLatency(out long latency);
    [PreserveSig] int GetCurrentPadding(out uint frames);
    [PreserveSig] int IsFormatSupported(int shareMode, IntPtr format, out IntPtr closest);
    [PreserveSig] int GetMixFormat(out IntPtr format);
    [PreserveSig] int GetDevicePeriod(out long defaultPeriod, out long minimumPeriod);
    [PreserveSig] int Start();
    [PreserveSig] int Stop();
    [PreserveSig] int Reset();
    [PreserveSig] int SetEventHandle(IntPtr handle);
    [PreserveSig] int GetService(ref Guid iid, [MarshalAs(UnmanagedType.IUnknown)] out object service);
}

[ComImport, Guid("F294ACFC-3146-4483-A7BF-ADDCA7C260E2"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IAudioRenderClient
{
    [PreserveSig] int GetBuffer(uint frames, out IntPtr data);
    [PreserveSig] int ReleaseBuffer(uint frames, uint flags);
}

[ComImport, Guid("CD63314F-3FBA-4A1B-812C-EF96358728E7"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IAudioClock
{
    [PreserveSig] int GetFrequency(out ulong frequency);
    [PreserveSig] int GetPosition(out ulong position, out ulong qpcPosition);
}

class BenchError : Exception
{
    public BenchError(string message) : base(message) { }
}

// A click every second of the audio stream: 5 ms of 2 kHz under a Hann
// window. The marker strip carries this stream's clock, so the analysis
// can tell how far a recording's sound sits from its picture.
class ClickTrack
{
    public const int Rate = 48000;
    public const int ClickSamples = 240;
    const double Amplitude = 0.25;

    IAudioClient client;
    IAudioRenderClient render;
    IAudioClock clock;
    ulong clockFrequency;
    uint bufferFrames;
    long written;
    Thread thread;
    volatile bool stop;
    readonly short[] click = new short[ClickSamples];
    public long LatencyHns;
    public string Problem;

    public bool Start()
    {
        try
        {
            for (int i = 0; i < ClickSamples; i++)
            {
                double window = 0.5 * (1 - Math.Cos(2 * Math.PI * i / (ClickSamples - 1)));
                click[i] = (short)Math.Round(32767 * Amplitude * window * Math.Sin(2 * Math.PI * 2000 * i / Rate));
            }
            IMMDeviceEnumerator devices = (IMMDeviceEnumerator)new MMDeviceEnumeratorClass();
            IMMDevice device;
            Gfx.Check(devices.GetDefaultAudioEndpoint(0, 0, out device), "Default playback device");
            Guid clientId = typeof(IAudioClient).GUID;
            object activated;
            Gfx.Check(device.Activate(ref clientId, 23, IntPtr.Zero, out activated), "Activating playback");
            client = (IAudioClient)activated;
            // 48 kHz stereo 16-bit; Windows converts to the device's own format.
            IntPtr format = Marshal.AllocHGlobal(18);
            Marshal.WriteInt16(format, 0, 1);
            Marshal.WriteInt16(format, 2, 2);
            Marshal.WriteInt32(format, 4, Rate);
            Marshal.WriteInt32(format, 8, Rate * 4);
            Marshal.WriteInt16(format, 12, 4);
            Marshal.WriteInt16(format, 14, 16);
            Marshal.WriteInt16(format, 16, 0);
            const uint autoConvert = 0x80000000, defaultQuality = 0x08000000;
            int hr = client.Initialize(0, autoConvert | defaultQuality, 500000, 0, format, IntPtr.Zero);
            Marshal.FreeHGlobal(format);
            Gfx.Check(hr, "Opening the playback stream");
            Gfx.Check(client.GetBufferSize(out bufferFrames), "Playback buffer size");
            client.GetStreamLatency(out LatencyHns);
            Guid renderId = typeof(IAudioRenderClient).GUID, clockId = typeof(IAudioClock).GUID;
            object service;
            Gfx.Check(client.GetService(ref renderId, out service), "Playback render service");
            render = (IAudioRenderClient)service;
            Gfx.Check(client.GetService(ref clockId, out service), "Playback clock");
            clock = (IAudioClock)service;
            Gfx.Check(clock.GetFrequency(out clockFrequency), "Playback clock frequency");
            Fill();
            Gfx.Check(client.Start(), "Starting playback");
            thread = new Thread(Run);
            thread.IsBackground = true;
            thread.Priority = ThreadPriority.AboveNormal;
            thread.Start();
            return true;
        }
        catch (Exception e)
        {
            Problem = e.Message;
            return false;
        }
    }

    void Run()
    {
        while (!stop)
        {
            Fill();
            Thread.Sleep(5);
        }
    }

    void Fill()
    {
        uint padding;
        if (client.GetCurrentPadding(out padding) < 0) return;
        uint frames = bufferFrames - padding;
        if (frames == 0) return;
        IntPtr data;
        if (render.GetBuffer(frames, out data) < 0) return;
        short[] samples = new short[frames * 2];
        for (uint i = 0; i < frames; i++)
        {
            long phase = (written + i) % Rate;
            short value = phase < ClickSamples ? click[phase] : (short)0;
            samples[i * 2] = value;
            samples[i * 2 + 1] = value;
        }
        Marshal.Copy(samples, 0, data, samples.Length);
        render.ReleaseBuffer(frames, 0);
        written += frames;
    }

    // The stream position the device is playing now, in milliseconds, or -1.
    public long NowMs(long nowHns)
    {
        ulong position, at;
        if (clock == null || clock.GetPosition(out position, out at) < 0 || position == 0) return -1;
        double ms = position * 1000.0 / clockFrequency + (nowHns - (long)at) / 10000.0;
        return ms < 0 ? -1 : (long)ms;
    }

    public void Stop()
    {
        stop = true;
        if (thread != null) thread.Join(500);
        if (client != null) client.Stop();
    }
}

static class Program
{
    static readonly CultureInfo Inv = CultureInfo.InvariantCulture;
    static bool quit;
    static Native.WndProc windowProc;

    [MTAThread]
    static int Main(string[] args)
    {
        try
        {
            if (args.Length == 0) throw new BenchError("Usage: BenchSource play|sample|tray|info [--option value]...");
            Dictionary<string, List<string>> options = Parse(args);
            switch (args[0])
            {
                case "play": return Play(options);
                case "sample": return Sample(options);
                case "tray": return Tray(options);
                case "info": return Info();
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

    // ---- display and windows ------------------------------------------------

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

    static IntPtr GleanTray(uint pid)
    {
        IntPtr window = IntPtr.Zero;
        while ((window = Native.FindWindowExW(IntPtr.Zero, window, "glean_tray", null)) != IntPtr.Zero)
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

    static IntPtr WindowProc(IntPtr hwnd, uint message, IntPtr wparam, IntPtr lparam)
    {
        if (message == Native.WM_CLOSE || (message == Native.WM_KEYDOWN && ((int)wparam == 0x1B || (int)wparam == 'Q')))
        {
            quit = true;
            return IntPtr.Zero;
        }
        if (message == Native.WM_SETCURSOR)
        {
            // No pointer over the picture: it would be recorded.
            Native.SetCursor(IntPtr.Zero);
            return (IntPtr)1;
        }
        return Native.DefWindowProcW(hwnd, message, wparam, lparam);
    }

    static bool Uncovered(IntPtr window, int width, int height)
    {
        for (int column = 0; column <= 8; column++)
        {
            for (int row = 0; row <= 6; row++)
            {
                Native.POINT point;
                point.X = 10 + (width - 20) * column / 8;
                point.Y = 10 + (height - 20) * row / 6;
                if (Native.WindowFromPoint(point) != window) return false;
            }
        }
        return true;
    }

    // ---- play ---------------------------------------------------------------

    class Event
    {
        public double At;
        public string Name;
        public int Command;
        public bool Fired;
        public bool Posted;
        public long Counter;
        public long Qpc;
    }

    const string LoadShader =
        "float4 vs(uint id : SV_VertexID) : SV_Position { return float4(id == 2 ? 3.0 : -1.0, id == 1 ? 3.0 : -1.0, 0.0, 1.0); }\n" +
        "float4 ps(float4 p : SV_Position) : SV_Target {\n" +
        "  float2 z = p.xy * (1.0 / 2560.0); float a = 0.0;\n" +
        "  for (int i = 0; i < ITERATIONS; i++) { z = float2(z.x * z.x - z.y * z.y, 2.0 * z.x * z.y) * 0.9 + float2(0.31, 0.17); a += dot(z, z) * 0.001; }\n" +
        "  return float4(frac(a), z.x, z.y, 1.0); }\n";

    static IntPtr Compile(string source, string entry, string target)
    {
        byte[] bytes = Encoding.ASCII.GetBytes(source);
        IntPtr code, errors;
        int hr = Gfx.D3DCompile(bytes, (UIntPtr)bytes.Length, "load", IntPtr.Zero, IntPtr.Zero, entry, target, 0, 0, out code, out errors);
        if (hr < 0)
        {
            string detail = errors == IntPtr.Zero ? "" : Marshal.PtrToStringAnsi(Gfx.Method<Gfx.BlobPointerFn>(errors, 3)(errors));
            throw new BenchError("Compiling the load shader failed: " + detail);
        }
        return code;
    }

    static int Play(Dictionary<string, List<string>> options)
    {
        string sceneFile = Text(options, "scene", null);
        string outDir = Text(options, "out", null);
        if (sceneFile == null || outDir == null) throw new BenchError("play needs --scene and --out");
        int seconds = Number(options, "seconds", 30);
        int sync = Number(options, "sync", 1);
        int step = Number(options, "step", 1);
        int load = Number(options, "load", 0);
        int expectHz = Number(options, "expect-hz", 240);
        bool byClock = Text(options, "timebase", "present") == "clock";
        bool wantAudio = Number(options, "audio", 1) != 0;
        uint trayPid = (uint)Number(options, "tray-pid", 0);
        if (seconds < 3 || seconds > 900 || sync < 0 || sync > 4 || step < 1 || load < 0) throw new BenchError("Bad play options");

        List<Event> events = new List<Event>();
        if (options.ContainsKey("at"))
        {
            foreach (string spec in options["at"])
            {
                string[] parts = spec.Split(':');
                Event e = new Event();
                e.At = double.Parse(parts[0], Inv);
                e.Name = parts[1];
                e.Command = parts.Length > 2 ? TrayCommand(parts[2]) : 0;
                events.Add(e);
            }
        }
        IntPtr tray = IntPtr.Zero;
        if (trayPid != 0)
        {
            tray = GleanTray(trayPid);
            if (tray == IntPtr.Zero) throw new BenchError("glean's tray window was not found for process " + trayPid);
        }

        Native.SetProcessDpiAwarenessContext((IntPtr)(-4));
        int[] mode = DisplayMode();

        // The scene: a header, the textures, then the per-frame copy lists.
        byte[] scene = File.ReadAllBytes(sceneFile);
        if (scene.Length < 28 || Encoding.ASCII.GetString(scene, 0, 8) != "GLBS0001") throw new BenchError("Not a benchmark scene file");
        int width = BitConverter.ToInt32(scene, 8), height = BitConverter.ToInt32(scene, 12), loop = BitConverter.ToInt32(scene, 16);
        int textureCount = BitConverter.ToInt32(scene, 20), opsPerFrame = BitConverter.ToInt32(scene, 24);
        if (mode[0] != width || mode[1] != height) throw new BenchError("The primary display must be " + width + "x" + height + ", not " + mode[0] + "x" + mode[1]);
        if (expectHz > 0 && Math.Abs(mode[2] - expectHz) > 1) throw new BenchError("The primary display must run at " + expectHz + " Hz, not " + mode[2]);

        Native.timeBeginPeriod(1);
        windowProc = WindowProc;
        Native.WNDCLASSEX wc = new Native.WNDCLASSEX();
        wc.Size = (uint)Marshal.SizeOf(typeof(Native.WNDCLASSEX));
        wc.WndProc = Marshal.GetFunctionPointerForDelegate(windowProc);
        wc.Instance = Native.GetModuleHandleW(IntPtr.Zero);
        wc.ClassName = "GleanBenchSource";
        if (Native.RegisterClassExW(ref wc) == 0) throw new BenchError("Could not register the window class");
        IntPtr window = Native.CreateWindowExW(0, wc.ClassName, "glean bench - Q to exit", Native.WS_POPUP, 0, 0, width, height,
            IntPtr.Zero, IntPtr.Zero, wc.Instance, IntPtr.Zero);
        if (window == IntPtr.Zero) throw new BenchError("Could not create the window");

        // Render on the adapter that drives the primary display.
        Guid factoryId = new Guid("770aae78-f26f-4dba-a829-253c83d1b387");
        IntPtr factory;
        Gfx.Check(Gfx.CreateDXGIFactory1(ref factoryId, out factory), "DXGI factory");
        IntPtr adapter = IntPtr.Zero;
        string adapterName = "";
        for (uint a = 0; adapter == IntPtr.Zero; a++)
        {
            IntPtr candidate;
            if (Gfx.Method<Gfx.EnumFn>(factory, 7)(factory, a, out candidate) < 0) break;
            for (uint o = 0; ; o++)
            {
                IntPtr output;
                if (Gfx.Method<Gfx.EnumFn>(candidate, 7)(candidate, o, out output) < 0) break;
                IntPtr desc = Marshal.AllocHGlobal(96);
                Gfx.Method<Gfx.GetDescFn>(output, 7)(output, desc);
                bool primary = Marshal.ReadInt32(desc, 64) == 0 && Marshal.ReadInt32(desc, 68) == 0;
                Marshal.FreeHGlobal(desc);
                Marshal.Release(output);
                if (primary) { adapter = candidate; break; }
            }
            if (adapter == IntPtr.Zero) Marshal.Release(candidate);
        }
        if (adapter == IntPtr.Zero) throw new BenchError("No graphics adapter drives the primary display");
        {
            IntPtr desc = Marshal.AllocHGlobal(320);
            Gfx.Method<Gfx.GetDescFn>(adapter, 8)(adapter, desc);
            adapterName = Marshal.PtrToStringUni(desc);
            Marshal.FreeHGlobal(desc);
        }

        const int bgra = 87;
        const uint allowTearing = 2048;
        Gfx.SwapChainDesc chain = new Gfx.SwapChainDesc();
        chain.Width = (uint)width;
        chain.Height = (uint)height;
        chain.Format = bgra;
        chain.SampleCount = 1;
        chain.BufferUsage = 0x20; // render target output
        chain.BufferCount = 3;
        chain.OutputWindow = window;
        chain.Windowed = 1;
        chain.SwapEffect = 4; // flip discard
        chain.Flags = sync == 0 ? allowTearing : 0;
        IntPtr swap, device, context;
        int level;
        Gfx.Check(Gfx.D3D11CreateDeviceAndSwapChain(adapter, 0, IntPtr.Zero, 0, IntPtr.Zero, 0, 7, ref chain, out swap, out device, out level, out context),
            "Creating the swap chain");
        // One frame queued at most, so a present reaches the screen on the next refresh.
        IntPtr dxgiDevice = Gfx.Query(device, new Guid("77db970f-6276-48ba-ba28-070143b4392c"), "IDXGIDevice1");
        Gfx.Method<Gfx.SetLatencyFn>(dxgiDevice, 12)(dxgiDevice, 1);

        Guid textureId = new Guid("6f15aaf2-d208-4e89-9ab4-489535d34f9c");
        IntPtr back;
        Gfx.Check(Gfx.Method<Gfx.GetBufferFn>(swap, 9)(swap, 0, ref textureId, out back), "Back buffer");

        Gfx.CreateTextureFn createTexture = Gfx.Method<Gfx.CreateTextureFn>(device, 5);
        GCHandle pinned = GCHandle.Alloc(scene, GCHandleType.Pinned);
        IntPtr[] textures = new IntPtr[textureCount];
        int offset = 28;
        for (int t = 0; t < textureCount; t++)
        {
            int w = BitConverter.ToInt32(scene, offset), h = BitConverter.ToInt32(scene, offset + 4);
            offset += 8;
            textures[t] = Immutable(createTexture, device, w, h, pinned.AddrOfPinnedObject() + offset);
            offset += w * h * 4;
        }
        int opsBase = offset;
        if (opsBase + loop * opsPerFrame * 28 != scene.Length) throw new BenchError("Truncated scene file");
        int[] ops = new int[loop * opsPerFrame * 7];
        Buffer.BlockCopy(scene, opsBase, ops, 0, ops.Length * 4);
        pinned.Free();
        scene = null;

        // Marker blocks: a black one and a white one, copied 128 times a frame.
        const int markW = 40, markH = 24, markColumns = 64;
        byte[] blocks = new byte[markW * 2 * markH * 4];
        for (int y = 0; y < markH; y++)
        {
            for (int x = 0; x < markW * 2; x++)
            {
                int o = (y * markW * 2 + x) * 4;
                byte v = x >= markW ? (byte)255 : (byte)0;
                blocks[o] = v; blocks[o + 1] = v; blocks[o + 2] = v; blocks[o + 3] = 255;
            }
        }
        GCHandle blockPin = GCHandle.Alloc(blocks, GCHandleType.Pinned);
        IntPtr markTexture = Immutable(createTexture, device, markW * 2, markH, blockPin.AddrOfPinnedObject());
        blockPin.Free();

        // The optional GPU load: a fixed amount of pixel-shader work per
        // frame, drawn into a texture that is never shown.
        Gfx.DrawFn draw = Gfx.Method<Gfx.DrawFn>(context, 13);
        Gfx.SetTargetsFn setTargets = Gfx.Method<Gfx.SetTargetsFn>(context, 33);
        IntPtr loadView = IntPtr.Zero;
        if (load > 0)
        {
            Gfx.Texture2DDesc desc = new Gfx.Texture2DDesc();
            desc.Width = (uint)width; desc.Height = (uint)height; desc.MipLevels = 1; desc.ArraySize = 1;
            desc.Format = 28; // R8G8B8A8_UNORM
            desc.SampleCount = 1; desc.BindFlags = 0x20;
            IntPtr target;
            Gfx.Check(createTexture(device, ref desc, IntPtr.Zero, out target), "Load target");
            Gfx.Check(Gfx.Method<Gfx.CreateViewFn>(device, 9)(device, target, IntPtr.Zero, out loadView), "Load target view");
            string source = LoadShader.Replace("ITERATIONS", load.ToString(Inv));
            IntPtr vsCode = Compile(source, "vs", "vs_5_0"), psCode = Compile(source, "ps", "ps_5_0");
            IntPtr vs, ps;
            Gfx.Check(Gfx.Method<Gfx.CreateShaderFn>(device, 12)(device, Gfx.Method<Gfx.BlobPointerFn>(vsCode, 3)(vsCode),
                Gfx.Method<Gfx.BlobSizeFn>(vsCode, 4)(vsCode), IntPtr.Zero, out vs), "Vertex shader");
            Gfx.Check(Gfx.Method<Gfx.CreateShaderFn>(device, 15)(device, Gfx.Method<Gfx.BlobPointerFn>(psCode, 3)(psCode),
                Gfx.Method<Gfx.BlobSizeFn>(psCode, 4)(psCode), IntPtr.Zero, out ps), "Pixel shader");
            Gfx.Method<Gfx.SetShaderFn>(context, 11)(context, vs, IntPtr.Zero, 0);
            Gfx.Method<Gfx.SetShaderFn>(context, 9)(context, ps, IntPtr.Zero, 0);
            Gfx.Method<Gfx.TopologyFn>(context, 24)(context, 4); // triangle list
            Gfx.Viewport viewport = new Gfx.Viewport();
            viewport.Width = width; viewport.Height = height; viewport.MaxDepth = 1;
            Gfx.Method<Gfx.SetViewportsFn>(context, 44)(context, 1, ref viewport);
        }

        ClickTrack audio = null;
        string audioProblem = "off";
        if (wantAudio)
        {
            audio = new ClickTrack();
            if (!audio.Start()) { audioProblem = audio.Problem; audio = null; }
        }

        Native.ShowWindow(window, 5);
        Native.SetForegroundWindow(window);

        Gfx.CopyRegionFn copy = Gfx.Method<Gfx.CopyRegionFn>(context, 46);
        Gfx.PresentFn present = Gfx.Method<Gfx.PresentFn>(swap, 8);
        uint presentFlags = sync == 0 ? 0x200u : 0u;

        int capacity = seconds * (sync == 0 ? 4000 : 260);
        uint[] logScene = new uint[capacity];
        long[] logQpc = new long[capacity];
        int[] logAudio = new int[capacity];
        List<string> perSecond = new List<string>();
        int presents = 0, occluded = 0, lastSecondPresents = 0;
        Gfx.Box box = new Gfx.Box();
        box.Back = 1;
        GC.Collect();
        System.Runtime.GCSettings.LatencyMode = System.Runtime.GCLatencyMode.SustainedLowLatency;

        long frequency = Stopwatch.Frequency;
        long start = Stopwatch.GetTimestamp();
        long startHns = NowHns();
        double startUtcMs = (DateTime.UtcNow - new DateTime(1970, 1, 1)).TotalMilliseconds;
        long lastSecond = start;
        int exitCode = 0;
        while (true)
        {
            Native.MSG message;
            while (Native.PeekMessageW(out message, IntPtr.Zero, 0, 0, 1))
            {
                Native.TranslateMessage(ref message);
                Native.DispatchMessageW(ref message);
            }
            if (quit) { exitCode = 2; break; }
            long now = Stopwatch.GetTimestamp();
            double elapsed = (double)(now - start) / frequency;
            if (elapsed >= seconds || presents >= capacity) break;

            int sceneIndex = byClock ? (int)((long)(elapsed * 240.0) % loop) : (int)(((long)presents * step) % loop);
            long audioMs = audio == null ? -1 : audio.NowMs(NowHns());

            if (loadView != IntPtr.Zero)
            {
                setTargets(context, 1, ref loadView, IntPtr.Zero);
                draw(context, 3, 0);
            }
            int at = (sceneIndex * opsPerFrame) * 7;
            for (int op = 0; op < opsPerFrame; op++, at += 7)
            {
                if (ops[at] < 0) continue;
                box.Left = (uint)ops[at + 1]; box.Top = (uint)ops[at + 2];
                box.Right = box.Left + (uint)ops[at + 3]; box.Bottom = box.Top + (uint)ops[at + 4];
                copy(context, back, 0, (uint)ops[at + 5], (uint)ops[at + 6], 0, textures[ops[at]], 0, ref box);
            }
            DrawMarkers(copy, context, back, markTexture, markW, markH, markColumns, presents, sceneIndex, audioMs);

            int hr = present(swap, (uint)sync, presentFlags);
            if (hr < 0) { Console.Error.WriteLine("Present failed: HRESULT 0x" + hr.ToString("X8")); exitCode = 1; break; }
            if (hr == 0x087A0001) occluded++;
            long shown = Stopwatch.GetTimestamp();
            logScene[presents] = (uint)sceneIndex;
            logQpc[presents] = shown;
            logAudio[presents] = (int)audioMs;
            presents++;

            double after = (double)(shown - start) / frequency;
            foreach (Event e in events)
            {
                if (e.Fired || after < e.At) continue;
                e.Fired = true;
                e.Counter = presents;
                e.Qpc = Stopwatch.GetTimestamp();
                if (e.Command != 0 && tray != IntPtr.Zero)
                    e.Posted = Native.PostMessageW(tray, Native.WM_COMMAND, (IntPtr)e.Command, IntPtr.Zero);
            }
            if (shown - lastSecond >= frequency)
            {
                double rate = (presents - lastSecondPresents) * (double)frequency / (shown - lastSecond);
                bool front = Native.GetForegroundWindow() == window;
                bool clear = Uncovered(window, width, height);
                string line = after.ToString("F3", Inv) + "," + presents + "," + rate.ToString("F2", Inv) + "," + (front ? 1 : 0) + "," + (clear ? 1 : 0);
                perSecond.Add(line);
                Console.WriteLine(line);
                Console.Out.Flush();
                lastSecond = shown;
                lastSecondPresents = presents;
            }
        }
        if (audio != null) audio.Stop();
        Native.DestroyWindow(window);

        Directory.CreateDirectory(outDir);
        using (BinaryWriter frames = new BinaryWriter(File.Create(Path.Combine(outDir, "frames.bin"))))
        {
            for (int i = 0; i < presents; i++)
            {
                frames.Write((uint)i);
                frames.Write(logScene[i]);
                frames.Write(logQpc[i]);
                frames.Write(logAudio[i]);
            }
        }
        StringBuilder json = new StringBuilder("{\n");
        json.Append("  \"qpcFrequency\": ").Append(frequency).Append(",\n");
        json.Append("  \"startQpc\": ").Append(start).Append(",\n");
        json.Append("  \"startHns\": ").Append(startHns).Append(",\n");
        json.Append("  \"startUtcMs\": ").Append(startUtcMs.ToString("F0", Inv)).Append(",\n");
        json.Append("  \"presents\": ").Append(presents).Append(",\n");
        json.Append("  \"occludedPresents\": ").Append(occluded).Append(",\n");
        json.Append("  \"exit\": ").Append(exitCode).Append(",\n");
        json.Append("  \"display\": {\"width\": ").Append(mode[0]).Append(", \"height\": ").Append(mode[1]).Append(", \"hz\": ").Append(mode[2]).Append("},\n");
        json.Append("  \"adapter\": ").Append(Quote(adapterName)).Append(",\n");
        json.Append("  \"options\": {\"seconds\": ").Append(seconds).Append(", \"sync\": ").Append(sync).Append(", \"step\": ").Append(step)
            .Append(", \"load\": ").Append(load).Append(", \"timebase\": ").Append(Quote(byClock ? "clock" : "present")).Append("},\n");
        json.Append("  \"audio\": {\"playing\": ").Append(audio != null ? "true" : "false").Append(", \"latencyHns\": ")
            .Append(audio != null ? audio.LatencyHns : 0).Append(", \"problem\": ").Append(Quote(audio != null ? "" : audioProblem)).Append("},\n");
        json.Append("  \"events\": [");
        for (int i = 0; i < events.Count; i++)
        {
            Event e = events[i];
            json.Append(i == 0 ? "\n" : ",\n").Append("    {\"name\": ").Append(Quote(e.Name)).Append(", \"at\": ").Append(e.At.ToString("F3", Inv))
                .Append(", \"fired\": ").Append(e.Fired ? "true" : "false").Append(", \"command\": ").Append(e.Command)
                .Append(", \"posted\": ").Append(e.Posted ? "true" : "false").Append(", \"counter\": ").Append(e.Counter)
                .Append(", \"qpc\": ").Append(e.Qpc).Append("}");
        }
        json.Append("\n  ],\n  \"seconds\": [");
        for (int i = 0; i < perSecond.Count; i++)
        {
            string[] p = perSecond[i].Split(',');
            json.Append(i == 0 ? "\n" : ",\n").Append("    {\"t\": ").Append(p[0]).Append(", \"presents\": ").Append(p[1]).Append(", \"fps\": ").Append(p[2])
                .Append(", \"foreground\": ").Append(p[3] == "1" ? "true" : "false").Append(", \"uncovered\": ").Append(p[4] == "1" ? "true" : "false").Append("}");
        }
        json.Append("\n  ]\n}\n");
        File.WriteAllText(Path.Combine(outDir, "player.json"), json.ToString());
        return exitCode;
    }

    static IntPtr Immutable(Gfx.CreateTextureFn create, IntPtr device, int width, int height, IntPtr pixels)
    {
        Gfx.Texture2DDesc desc = new Gfx.Texture2DDesc();
        desc.Width = (uint)width; desc.Height = (uint)height; desc.MipLevels = 1; desc.ArraySize = 1;
        desc.Format = 87; desc.SampleCount = 1; desc.Usage = 1; desc.BindFlags = 8;
        Gfx.SubresourceData data = new Gfx.SubresourceData();
        data.Memory = pixels;
        data.Pitch = (uint)width * 4;
        IntPtr initial = Marshal.AllocHGlobal(Marshal.SizeOf(typeof(Gfx.SubresourceData)));
        Marshal.StructureToPtr(data, initial, false);
        IntPtr texture;
        int hr = create(device, ref desc, initial, out texture);
        Marshal.FreeHGlobal(initial);
        Gfx.Check(hr, "Uploading a " + width + "x" + height + " texture");
        return texture;
    }

    static readonly byte[] markBits = new byte[128];

    static int Crc16(byte[] bytes)
    {
        int crc = 0xffff;
        foreach (byte b in bytes)
        {
            crc ^= b << 8;
            for (int bit = 0; bit < 8; bit++) crc = (crc & 0x8000) != 0 ? ((crc << 1) ^ 0x1021) & 0xffff : (crc << 1) & 0xffff;
        }
        return crc;
    }

    // The same layout as encodeMarkers in bench/lib/scene.cjs.
    static void DrawMarkers(Gfx.CopyRegionFn copy, IntPtr context, IntPtr back, IntPtr blocks, int w, int h, int columns,
        int counter, int sceneIndex, long audioMs)
    {
        Array.Clear(markBits, 0, markBits.Length);
        bool valid = audioMs >= 0;
        long audio = valid ? audioMs % (1L << 24) : 0;
        for (int i = 0; i < 24; i++) markBits[i] = (byte)((counter >> i) & 1);
        for (int i = 0; i < 12; i++) markBits[24 + i] = (byte)((sceneIndex >> i) & 1);
        for (int i = 0; i < 24; i++) markBits[36 + i] = (byte)((audio >> i) & 1);
        markBits[60] = valid ? (byte)1 : (byte)0;
        byte[] packed = new byte[8];
        for (int i = 0; i < 64; i++) packed[i >> 3] |= (byte)(markBits[i] << (i & 7));
        int crc = Crc16(packed);
        for (int i = 0; i < 16; i++) markBits[64 + i] = (byte)((crc >> i) & 1);
        for (int i = 0; i < 8; i++) markBits[80 + i] = (byte)(i % 2 == 0 ? 1 : 0);
        Gfx.Box box = new Gfx.Box();
        box.Bottom = (uint)h; box.Back = 1;
        for (int i = 0; i < 128; i++)
        {
            box.Left = markBits[i] != 0 ? (uint)w : 0u;
            box.Right = box.Left + (uint)w;
            copy(context, back, 0, (uint)((i % columns) * w), (uint)((i / columns) * h), 0, blocks, 0, ref box);
        }
    }

    // ---- sample -------------------------------------------------------------

    class Watched
    {
        public string Name;
        public int Pid;
        public Process Process;
        public List<PerformanceCounter> Engines = new List<PerformanceCounter>();
        public List<string> EngineTypes = new List<string>();
    }

    static long FileTime(Native.FILETIME t) { return ((long)t.High << 32) | t.Low; }

    static void FindEngines(Watched w)
    {
        try
        {
            PerformanceCounterCategory category = new PerformanceCounterCategory("GPU Engine");
            string prefix = "pid_" + w.Pid + "_";
            foreach (string instance in category.GetInstanceNames())
            {
                if (!instance.StartsWith(prefix)) continue;
                int at = instance.IndexOf("engtype_");
                if (at < 0) continue;
                PerformanceCounter counter = new PerformanceCounter("GPU Engine", "Utilization Percentage", instance, true);
                counter.NextValue();
                w.Engines.Add(counter);
                w.EngineTypes.Add(instance.Substring(at + 8));
            }
        }
        catch (Exception) { }
    }

    static int Sample(Dictionary<string, List<string>> options)
    {
        string outFile = Text(options, "out", null);
        int interval = Number(options, "interval-ms", 1000);
        int seconds = Number(options, "seconds", 600);
        if (outFile == null) throw new BenchError("sample needs --out");
        List<Watched> watched = new List<Watched>();
        if (options.ContainsKey("pid"))
        {
            foreach (string spec in options["pid"])
            {
                string[] parts = spec.Split('=');
                Watched w = new Watched();
                w.Name = parts[0];
                w.Pid = int.Parse(parts[1], Inv);
                try { w.Process = Process.GetProcessById(w.Pid); } catch (ArgumentException) { throw new BenchError("No process " + w.Pid); }
                FindEngines(w);
                watched.Add(w);
            }
        }
        using (StreamWriter file = new StreamWriter(outFile))
        {
            StringBuilder header = new StringBuilder("utcMs,systemCpuPct,availableMiB");
            foreach (Watched w in watched)
                header.Append(',').Append(w.Name).Append("CpuSec,").Append(w.Name).Append("WorkingMiB,").Append(w.Name).Append("PrivateMiB,")
                    .Append(w.Name).Append("Gpu3dPct,").Append(w.Name).Append("GpuEncodePct,").Append(w.Name).Append("GpuCopyPct");
            file.WriteLine(header);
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
                bool gone = false;
                foreach (Watched w in watched)
                {
                    w.Process.Refresh();
                    if (w.Process.HasExited) { gone = true; break; }
                    // Engines appear once the process first uses them.
                    if (w.Engines.Count == 0 && tick % 5 == 1) FindEngines(w);
                    double threeD = 0, encode = 0, copyEngine = 0;
                    for (int i = 0; i < w.Engines.Count; i++)
                    {
                        float value;
                        try { value = w.Engines[i].NextValue(); } catch (Exception) { continue; }
                        if (w.EngineTypes[i] == "3D") threeD += value;
                        else if (w.EngineTypes[i] == "VideoEncode") encode += value;
                        else if (w.EngineTypes[i] == "Copy") copyEngine += value;
                    }
                    row.Append(',').Append(w.Process.TotalProcessorTime.TotalSeconds.ToString("F4", Inv))
                        .Append(',').Append((w.Process.WorkingSet64 / 1048576.0).ToString("F1", Inv))
                        .Append(',').Append((w.Process.PrivateMemorySize64 / 1048576.0).ToString("F1", Inv))
                        .Append(',').Append(w.Engines.Count == 0 ? "" : threeD.ToString("F2", Inv))
                        .Append(',').Append(w.Engines.Count == 0 ? "" : encode.ToString("F2", Inv))
                        .Append(',').Append(w.Engines.Count == 0 ? "" : copyEngine.ToString("F2", Inv));
                }
                if (gone) break;
                file.WriteLine(row);
                file.Flush();
            }
        }
        return 0;
    }

    // ---- tray and info ------------------------------------------------------

    static int Tray(Dictionary<string, List<string>> options)
    {
        uint pid = (uint)Number(options, "pid", 0);
        IntPtr window = GleanTray(pid);
        if (window == IntPtr.Zero) throw new BenchError("glean's tray window was not found for process " + pid);
        int command = TrayCommand(Text(options, "cmd", ""));
        if (!Native.PostMessageW(window, Native.WM_COMMAND, (IntPtr)command, IntPtr.Zero)) throw new BenchError("The tray command was not accepted");
        Console.WriteLine("{\"posted\": true}");
        return 0;
    }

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
        while ((window = Native.FindWindowExW(IntPtr.Zero, window, "glean_tray", null)) != IntPtr.Zero)
        {
            uint owner;
            Native.GetWindowThreadProcessId(window, out owner);
            trays.Append(trays.Length == 0 ? "" : ", ").Append(owner);
        }
        Console.WriteLine("{\"display\": {\"width\": " + mode[0] + ", \"height\": " + mode[1] + ", \"hz\": " + mode[2] + "}, \"idleSeconds\": " +
            idle.ToString("F1", Inv) + ", \"foreground\": {\"title\": " + Quote(title.ToString()) + ", \"class\": " + Quote(kind.ToString()) +
            ", \"pid\": " + frontPid + ", \"fullscreen\": " + (fullscreen ? "true" : "false") + "}, \"gleanTrayPids\": [" + trays + "]}");
        return 0;
    }
}
