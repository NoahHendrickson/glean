// BenchSource play: shows the scene full screen, logs every present and
// posts the recorder's tray commands on schedule.
//
// In order: read the options, load the scene file, open a borderless window
// on the primary display with a D3D11 swap chain, upload the textures, then
// each frame copy that frame's rectangles and its marker strip into the back
// buffer and present. Afterwards write frames.bin and player.json.

using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;

static partial class Program
{
    static bool quit;
    static Native.WndProc windowProc;

    // A moment on the run's timeline, and the tray command sent with it.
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

    class PlayOptions
    {
        public string SceneFile, OutDir;
        public int Seconds, Sync, Step, Load, ExpectHz;
        public bool ByClock, WantAudio;
        public IntPtr Tray;
        public List<Event> Events = new List<Event>();
    }

    // The scene file: a header, the textures, then the per-frame copy lists
    // (see `serialize` in bench/lib/scene.cjs).
    class Scene
    {
        public byte[] Bytes;
        public int Width, Height, Loop, OpsPerFrame;
        public int[] TextureOffset, TextureWidth, TextureHeight;
        public int[] Ops;
    }

    // The window and the D3D11 objects that draw into it.
    class Screen
    {
        public IntPtr Window, Swap, Device, Context, Back;
        public string Adapter;
        public Gfx.CreateTextureFn CreateTexture;
    }

    // One second of the run, as printed while it runs and kept in player.json.
    struct Second
    {
        public double T;
        public int Presents;
        public double Fps;
        public bool Foreground, Uncovered;
    }

    // What the run logged.
    class PlayLog
    {
        public uint[] Scene;
        public long[] Qpc;
        public int[] Audio;
        public List<Second> Seconds = new List<Second>();
        public int Presents, Occluded, Exit;
        public long Frequency, Start, StartHns;
        public double StartUtcMs;
    }

    static PlayOptions ReadPlayOptions(Dictionary<string, List<string>> options)
    {
        PlayOptions o = new PlayOptions();
        o.SceneFile = Text(options, "scene", null);
        o.OutDir = Text(options, "out", null);
        if (o.SceneFile == null || o.OutDir == null) throw new BenchError("play needs --scene and --out");
        o.Seconds = Number(options, "seconds", 30);
        o.Sync = Number(options, "sync", 1);
        o.Step = Number(options, "step", 1);
        o.Load = Number(options, "load", 0);
        o.ExpectHz = Number(options, "expect-hz", 240);
        o.ByClock = Text(options, "timebase", "present") == "clock";
        o.WantAudio = Number(options, "audio", 1) != 0;
        uint trayPid = (uint)Number(options, "tray-pid", 0);
        if (o.Seconds < 3 || o.Seconds > 900 || o.Sync < 0 || o.Sync > 4 || o.Step < 1 || o.Load < 0) throw new BenchError("Bad play options");
        if (options.ContainsKey("at"))
        {
            foreach (string spec in options["at"])
            {
                string[] parts = spec.Split(':');
                Event e = new Event();
                e.At = double.Parse(parts[0], Inv);
                e.Name = parts[1];
                e.Command = parts.Length > 2 ? TrayCommand(parts[2]) : 0;
                o.Events.Add(e);
            }
        }
        if (trayPid != 0)
        {
            o.Tray = ReverieTray(trayPid);
            if (o.Tray == IntPtr.Zero) throw new BenchError("Reverie's tray window was not found for process " + trayPid);
        }
        return o;
    }

    static Scene LoadScene(string file)
    {
        Scene s = new Scene();
        byte[] b = File.ReadAllBytes(file);
        if (b.Length < 28 || Encoding.ASCII.GetString(b, 0, 8) != "GLBS0001") throw new BenchError("Not a benchmark scene file");
        s.Bytes = b;
        s.Width = BitConverter.ToInt32(b, 8);
        s.Height = BitConverter.ToInt32(b, 12);
        s.Loop = BitConverter.ToInt32(b, 16);
        int textureCount = BitConverter.ToInt32(b, 20);
        s.OpsPerFrame = BitConverter.ToInt32(b, 24);
        s.TextureOffset = new int[textureCount];
        s.TextureWidth = new int[textureCount];
        s.TextureHeight = new int[textureCount];
        int offset = 28;
        for (int t = 0; t < textureCount; t++)
        {
            if (offset + 8 > b.Length) throw new BenchError("Truncated scene file");
            s.TextureWidth[t] = BitConverter.ToInt32(b, offset);
            s.TextureHeight[t] = BitConverter.ToInt32(b, offset + 4);
            offset += 8;
            s.TextureOffset[t] = offset;
            offset += s.TextureWidth[t] * s.TextureHeight[t] * 4;
        }
        if (offset + s.Loop * s.OpsPerFrame * 28 != b.Length) throw new BenchError("Truncated scene file");
        s.Ops = new int[s.Loop * s.OpsPerFrame * 7];
        Buffer.BlockCopy(b, offset, s.Ops, 0, s.Ops.Length * 4);
        return s;
    }

    // ---- the window and the device ----------------------------------------------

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

    // Is the window what is on screen, across a grid of points?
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

    // The adapter that drives the primary display, and its name.
    static IntPtr PrimaryAdapter(out string name)
    {
        Guid factoryId = new Guid("770aae78-f26f-4dba-a829-253c83d1b387");
        IntPtr factory;
        Gfx.Check(Gfx.CreateDXGIFactory1(ref factoryId, out factory), "DXGI factory");
        IntPtr adapter = IntPtr.Zero;
        for (uint a = 0; adapter == IntPtr.Zero; a++)
        {
            IntPtr candidate;
            if (Gfx.Method<Gfx.EnumFn>(factory, 7)(factory, a, out candidate) < 0) break;
            for (uint o = 0; ; o++)
            {
                IntPtr output;
                if (Gfx.Method<Gfx.EnumFn>(candidate, 7)(candidate, o, out output) < 0) break;
                IntPtr outputDesc = Marshal.AllocHGlobal(96);
                Gfx.Method<Gfx.GetDescFn>(output, 7)(output, outputDesc);
                bool primary = Marshal.ReadInt32(outputDesc, 64) == 0 && Marshal.ReadInt32(outputDesc, 68) == 0;
                Marshal.FreeHGlobal(outputDesc);
                Marshal.Release(output);
                if (primary) { adapter = candidate; break; }
            }
            if (adapter == IntPtr.Zero) Marshal.Release(candidate);
        }
        if (adapter == IntPtr.Zero) throw new BenchError("No graphics adapter drives the primary display");
        IntPtr desc = Marshal.AllocHGlobal(320);
        Gfx.Method<Gfx.GetDescFn>(adapter, 8)(adapter, desc);
        name = Marshal.PtrToStringUni(desc);
        Marshal.FreeHGlobal(desc);
        return adapter;
    }

    // A borderless window, not yet shown. Q, Esc or closing it sets `quit`.
    static IntPtr CreatePopup(string title, int x, int y, int width, int height)
    {
        windowProc = WindowProc;
        Native.WNDCLASSEX wc = new Native.WNDCLASSEX();
        wc.Size = (uint)Marshal.SizeOf(typeof(Native.WNDCLASSEX));
        wc.WndProc = Marshal.GetFunctionPointerForDelegate(windowProc);
        wc.Instance = Native.GetModuleHandleW(IntPtr.Zero);
        wc.ClassName = "ReverieBenchSource";
        if (Native.RegisterClassExW(ref wc) == 0) throw new BenchError("Could not register the window class");
        IntPtr window = Native.CreateWindowExW(0, wc.ClassName, title, Native.WS_POPUP, x, y, width, height,
            IntPtr.Zero, IntPtr.Zero, wc.Instance, IntPtr.Zero);
        if (window == IntPtr.Zero) throw new BenchError("Could not create the window");
        return window;
    }

    // A borderless window covering the primary display and a flip-model
    // swap chain on it. `sync` 0 presents without waiting for the refresh.
    static Screen OpenScreen(int width, int height, int sync)
    {
        Screen s = new Screen();
        s.Window = CreatePopup("Reverie bench - Q to exit", 0, 0, width, height);

        IntPtr adapter = PrimaryAdapter(out s.Adapter);
        const int bgra = 87;
        const uint allowTearing = 2048;
        Gfx.SwapChainDesc chain = new Gfx.SwapChainDesc();
        chain.Width = (uint)width;
        chain.Height = (uint)height;
        chain.Format = bgra;
        chain.SampleCount = 1;
        chain.BufferUsage = 0x20; // render target output
        chain.BufferCount = 3;
        chain.OutputWindow = s.Window;
        chain.Windowed = 1;
        chain.SwapEffect = 4; // flip discard
        chain.Flags = sync == 0 ? allowTearing : 0;
        int level;
        Gfx.Check(Gfx.D3D11CreateDeviceAndSwapChain(adapter, 0, IntPtr.Zero, 0, IntPtr.Zero, 0, 7, ref chain, out s.Swap, out s.Device, out level, out s.Context),
            "Creating the swap chain");
        // One frame queued at most, so a present reaches the screen on the next refresh.
        IntPtr dxgiDevice = Gfx.Query(s.Device, new Guid("77db970f-6276-48ba-ba28-070143b4392c"), "IDXGIDevice1");
        Gfx.Method<Gfx.SetLatencyFn>(dxgiDevice, 12)(dxgiDevice, 1);

        Guid textureId = new Guid("6f15aaf2-d208-4e89-9ab4-489535d34f9c");
        Gfx.Check(Gfx.Method<Gfx.GetBufferFn>(s.Swap, 9)(s.Swap, 0, ref textureId, out s.Back), "Back buffer");
        s.CreateTexture = Gfx.Method<Gfx.CreateTextureFn>(s.Device, 5);
        return s;
    }

    // A texture that is filled once, from BGRA pixels.
    static IntPtr Immutable(Screen screen, int width, int height, IntPtr pixels)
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
        int hr = screen.CreateTexture(screen.Device, ref desc, initial, out texture);
        Marshal.FreeHGlobal(initial);
        Gfx.Check(hr, "Uploading a " + width + "x" + height + " texture");
        return texture;
    }

    static IntPtr[] UploadTextures(Screen screen, Scene scene)
    {
        GCHandle pinned = GCHandle.Alloc(scene.Bytes, GCHandleType.Pinned);
        IntPtr[] textures = new IntPtr[scene.TextureOffset.Length];
        for (int t = 0; t < textures.Length; t++)
            textures[t] = Immutable(screen, scene.TextureWidth[t], scene.TextureHeight[t], pinned.AddrOfPinnedObject() + scene.TextureOffset[t]);
        pinned.Free();
        return textures;
    }

    // ---- the GPU load -----------------------------------------------------------------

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

    // The optional GPU load: a fixed amount of pixel-shader work per frame
    // (`load` iterations a pixel), drawn into a texture that is never shown.
    // Returns that texture's view, or zero for no load.
    static IntPtr PrepareLoad(Screen screen, int width, int height, int load)
    {
        if (load <= 0) return IntPtr.Zero;
        IntPtr device = screen.Device, context = screen.Context;
        Gfx.Texture2DDesc desc = new Gfx.Texture2DDesc();
        desc.Width = (uint)width; desc.Height = (uint)height; desc.MipLevels = 1; desc.ArraySize = 1;
        desc.Format = 28; // R8G8B8A8_UNORM
        desc.SampleCount = 1; desc.BindFlags = 0x20;
        IntPtr target, view;
        Gfx.Check(screen.CreateTexture(device, ref desc, IntPtr.Zero, out target), "Load target");
        Gfx.Check(Gfx.Method<Gfx.CreateViewFn>(device, 9)(device, target, IntPtr.Zero, out view), "Load target view");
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
        return view;
    }

    // ---- the run ------------------------------------------------------------------------

    // Presents frames until the time is up or the window is closed.
    static PlayLog Present(PlayOptions o, Scene scene, Screen screen, IntPtr[] textures, IntPtr markTexture, IntPtr loadView, ClickTrack audio)
    {
        IntPtr context = screen.Context, back = screen.Back, swap = screen.Swap;
        Gfx.DrawFn draw = Gfx.Method<Gfx.DrawFn>(context, 13);
        Gfx.SetTargetsFn setTargets = Gfx.Method<Gfx.SetTargetsFn>(context, 33);
        Gfx.CopyRegionFn copy = Gfx.Method<Gfx.CopyRegionFn>(context, 46);
        Gfx.PresentFn present = Gfx.Method<Gfx.PresentFn>(swap, 8);
        uint presentFlags = o.Sync == 0 ? 0x200u : 0u;
        int[] ops = scene.Ops;
        int opsPerFrame = scene.OpsPerFrame, loop = scene.Loop;

        int capacity = o.Seconds * (o.Sync == 0 ? 4000 : 260);
        PlayLog log = new PlayLog();
        log.Scene = new uint[capacity];
        log.Qpc = new long[capacity];
        log.Audio = new int[capacity];
        int presents = 0, lastSecondPresents = 0;
        Gfx.Box box = new Gfx.Box();
        box.Back = 1;
        GC.Collect();
        System.Runtime.GCSettings.LatencyMode = System.Runtime.GCLatencyMode.SustainedLowLatency;

        long frequency = Stopwatch.Frequency;
        long start = Stopwatch.GetTimestamp();
        log.Frequency = frequency;
        log.Start = start;
        log.StartHns = NowHns();
        log.StartUtcMs = (DateTime.UtcNow - new DateTime(1970, 1, 1)).TotalMilliseconds;
        long lastSecond = start;
        while (true)
        {
            Native.MSG message;
            while (Native.PeekMessageW(out message, IntPtr.Zero, 0, 0, 1))
            {
                Native.TranslateMessage(ref message);
                Native.DispatchMessageW(ref message);
            }
            if (quit) { log.Exit = 2; break; }
            long now = Stopwatch.GetTimestamp();
            double elapsed = (double)(now - start) / frequency;
            if (elapsed >= o.Seconds || presents >= capacity) break;

            int sceneIndex = o.ByClock ? (int)((long)(elapsed * 240.0) % loop) : (int)(((long)presents * o.Step) % loop);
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
            DrawMarkers(copy, context, back, markTexture, presents, sceneIndex, audioMs);

            int hr = present(swap, (uint)o.Sync, presentFlags);
            if (hr < 0) { Console.Error.WriteLine("Present failed: HRESULT 0x" + hr.ToString("X8")); log.Exit = 1; break; }
            if (hr == 0x087A0001) log.Occluded++;
            long shown = Stopwatch.GetTimestamp();
            log.Scene[presents] = (uint)sceneIndex;
            log.Qpc[presents] = shown;
            log.Audio[presents] = (int)audioMs;
            presents++;

            double after = (double)(shown - start) / frequency;
            foreach (Event e in o.Events)
            {
                if (e.Fired || after < e.At) continue;
                e.Fired = true;
                e.Counter = presents;
                e.Qpc = Stopwatch.GetTimestamp();
                if (e.Command != 0 && o.Tray != IntPtr.Zero)
                    e.Posted = Native.PostMessageW(o.Tray, Native.WM_COMMAND, (IntPtr)e.Command, IntPtr.Zero);
            }
            if (shown - lastSecond >= frequency)
            {
                Second second = new Second();
                second.T = after;
                second.Presents = presents;
                second.Fps = (presents - lastSecondPresents) * (double)frequency / (shown - lastSecond);
                second.Foreground = Native.GetForegroundWindow() == screen.Window;
                second.Uncovered = Uncovered(screen.Window, scene.Width, scene.Height);
                log.Seconds.Add(second);
                // Not in front, or pushed out of it, in the first seconds,
                // before anything is measured: take the place again. That
                // can hold presents up for half a second, so the next
                // second's rate is counted from when it is done: the second
                // after a retry at 2 s is past 3 s, where the rate is judged.
                long counted = shown;
                if (!second.Foreground && after < 3.0)
                {
                    TakeForeground(screen.Window, true);
                    counted = Stopwatch.GetTimestamp();
                }
                // The runner reads these lines as they come: clock, presents, rate, in front, uncovered.
                Console.WriteLine(second.T.ToString("F3", Inv) + "," + second.Presents + "," + second.Fps.ToString("F2", Inv) + "," +
                    (second.Foreground ? 1 : 0) + "," + (second.Uncovered ? 1 : 0));
                Console.Out.Flush();
                lastSecond = counted;
                lastSecondPresents = presents;
            }
        }
        log.Presents = presents;
        return log;
    }

    // frames.bin (one record per present; the layout is `packFrames` in
    // bench/lib/clip.cjs) and player.json.
    static void WriteLog(PlayOptions o, int[] mode, string adapter, ClickTrack audio, string audioProblem, PlayLog log)
    {
        Directory.CreateDirectory(o.OutDir);
        using (BinaryWriter frames = new BinaryWriter(File.Create(Path.Combine(o.OutDir, "frames.bin"))))
        {
            for (int i = 0; i < log.Presents; i++)
            {
                frames.Write((uint)i);
                frames.Write(log.Scene[i]);
                frames.Write(log.Qpc[i]);
                frames.Write(log.Audio[i]);
            }
        }
        StringBuilder json = new StringBuilder("{\n");
        json.Append("  \"qpcFrequency\": ").Append(log.Frequency).Append(",\n");
        json.Append("  \"startQpc\": ").Append(log.Start).Append(",\n");
        json.Append("  \"startHns\": ").Append(log.StartHns).Append(",\n");
        json.Append("  \"startUtcMs\": ").Append(log.StartUtcMs.ToString("F0", Inv)).Append(",\n");
        json.Append("  \"presents\": ").Append(log.Presents).Append(",\n");
        json.Append("  \"occludedPresents\": ").Append(log.Occluded).Append(",\n");
        json.Append("  \"exit\": ").Append(log.Exit).Append(",\n");
        json.Append("  \"display\": {\"width\": ").Append(mode[0]).Append(", \"height\": ").Append(mode[1]).Append(", \"hz\": ").Append(mode[2]).Append("},\n");
        json.Append("  \"adapter\": ").Append(Quote(adapter)).Append(",\n");
        json.Append("  \"options\": {\"seconds\": ").Append(o.Seconds).Append(", \"sync\": ").Append(o.Sync).Append(", \"step\": ").Append(o.Step)
            .Append(", \"load\": ").Append(o.Load).Append(", \"timebase\": ").Append(Quote(o.ByClock ? "clock" : "present")).Append("},\n");
        json.Append("  \"audio\": {\"playing\": ").Append(Json(audio != null)).Append(", \"latencyHns\": ")
            .Append(audio != null ? audio.LatencyHns : 0).Append(", \"problem\": ").Append(Quote(audio != null ? "" : audioProblem)).Append("},\n");
        json.Append("  \"events\": [");
        for (int i = 0; i < o.Events.Count; i++)
        {
            Event e = o.Events[i];
            json.Append(i == 0 ? "\n" : ",\n").Append("    {\"name\": ").Append(Quote(e.Name)).Append(", \"at\": ").Append(e.At.ToString("F3", Inv))
                .Append(", \"fired\": ").Append(Json(e.Fired)).Append(", \"command\": ").Append(e.Command)
                .Append(", \"posted\": ").Append(Json(e.Posted)).Append(", \"counter\": ").Append(e.Counter)
                .Append(", \"qpc\": ").Append(e.Qpc).Append("}");
        }
        json.Append("\n  ],\n  \"seconds\": [");
        for (int i = 0; i < log.Seconds.Count; i++)
        {
            Second s = log.Seconds[i];
            json.Append(i == 0 ? "\n" : ",\n").Append("    {\"t\": ").Append(s.T.ToString("F3", Inv)).Append(", \"presents\": ").Append(s.Presents)
                .Append(", \"fps\": ").Append(s.Fps.ToString("F2", Inv)).Append(", \"foreground\": ").Append(Json(s.Foreground))
                .Append(", \"uncovered\": ").Append(Json(s.Uncovered)).Append("}");
        }
        json.Append("\n  ]\n}\n");
        File.WriteAllText(Path.Combine(o.OutDir, "player.json"), json.ToString());
    }

    static int Play(Dictionary<string, List<string>> options)
    {
        PlayOptions o = ReadPlayOptions(options);
        Native.SetProcessDpiAwarenessContext((IntPtr)(-4));
        int[] mode = DisplayMode();
        Scene scene = LoadScene(o.SceneFile);
        if (mode[0] != scene.Width || mode[1] != scene.Height)
            throw new BenchError("The primary display must be " + scene.Width + "x" + scene.Height + ", not " + mode[0] + "x" + mode[1]);
        if (o.ExpectHz > 0 && Math.Abs(mode[2] - o.ExpectHz) > 1) throw new BenchError("The primary display must run at " + o.ExpectHz + " Hz, not " + mode[2]);

        Native.timeBeginPeriod(1);
        Screen screen = OpenScreen(scene.Width, scene.Height, o.Sync);
        IntPtr[] textures = UploadTextures(screen, scene);
        scene.Bytes = null;
        IntPtr markTexture = MarkerBlocks(screen);
        IntPtr loadView = PrepareLoad(screen, scene.Width, scene.Height, o.Load);

        ClickTrack audio = null;
        string audioProblem = "off";
        if (o.WantAudio)
        {
            audio = new ClickTrack();
            if (!audio.Start()) { audioProblem = audio.Problem; audio = null; }
        }

        Native.ShowWindow(screen.Window, 5);
        // If this fails the run goes on: each second's log line says whether
        // the source was in front, and the pass is judged on that.
        TakeForeground(screen.Window, true);
        PlayLog log = Present(o, scene, screen, textures, markTexture, loadView, audio);
        if (audio != null) audio.Stop();
        Native.DestroyWindow(screen.Window);
        WriteLog(o, mode, screen.Adapter, audio, audioProblem, log);
        return log.Exit;
    }
}
