// Making the source the foreground window, which Windows does not always
// allow, and `BenchSource front`, which tries it with a small window.
//
// A window that is shown is put on top, but it becomes the foreground
// (active) window only if Windows lets its program take that place: the
// program had the last keystroke or click, or was started by the program
// in front, and so on. A source started from a script is often none of
// those. It is then drawn on top and uncovered, but is not the foreground
// window, and a pass run like that is thrown away: a window that is not
// in front may reach the screen by another path than a game's does.

using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Text;

static partial class Program
{
    // "title" (class, process N), for messages.
    static string Describe(IntPtr window)
    {
        if (window == IntPtr.Zero) return "no window";
        StringBuilder title = new StringBuilder(256), kind = new StringBuilder(256);
        Native.GetWindowTextW(window, title, 256);
        Native.GetClassNameW(window, kind, 256);
        uint pid;
        Native.GetWindowThreadProcessId(window, out pid);
        return "\"" + title + "\" (" + kind + ", process " + pid + ")";
    }

    // Handles the window's messages for a while, or until `until` holds.
    static void Pump(int ms, Func<bool> until)
    {
        Stopwatch clock = Stopwatch.StartNew();
        while (clock.ElapsedMilliseconds < ms && !(until != null && until()))
        {
            Native.MSG message;
            while (Native.PeekMessageW(out message, IntPtr.Zero, 0, 0, 1))
            {
                Native.TranslateMessage(ref message);
                Native.DispatchMessageW(ref message);
            }
            System.Threading.Thread.Sleep(5);
        }
    }

    // Makes `window` the foreground window; returns whether it is.
    // First by asking. If Windows says no, by attaching this thread's input
    // to the thread that owns the foreground window for the length of the
    // request: it then counts as coming from the program in front, which
    // is allowed to hand the foreground over. No keystroke or click is
    // faked, so the PC still reads as idle. `attach` false leaves that out.
    static bool TakeForeground(IntPtr window, bool attach)
    {
        Func<bool> inFront = () => Native.GetForegroundWindow() == window;
        Native.SetForegroundWindow(window);
        Pump(150, inFront);
        if (inFront() || !attach) return inFront();

        uint pid;
        uint front = Native.GetWindowThreadProcessId(Native.GetForegroundWindow(), out pid);
        uint me = Native.GetCurrentThreadId();
        bool attached = front != 0 && front != me && Native.AttachThreadInput(me, front, true);
        Native.BringWindowToTop(window);
        Native.SetForegroundWindow(window);
        if (attached) Native.AttachThreadInput(me, front, false);
        Pump(350, inFront);
        return inFront();
    }

    // BenchSource front [--attach 0|1] [--hold-ms N]: shows a small window
    // for a moment, tries to make it the foreground window and says how
    // that went. It is how the foreground code is tried without taking the
    // display over.
    static int Front(Dictionary<string, List<string>> options)
    {
        bool attach = Number(options, "attach", 1) != 0;
        int hold = Number(options, "hold-ms", 600);
        string before = Describe(Native.GetForegroundWindow());
        IntPtr window = CreatePopup("Reverie bench - foreground check", 60, 60, 420, 120);
        Native.ShowWindow(window, 5);
        bool took = TakeForeground(window, attach);
        Pump(hold, null);
        bool held = Native.GetForegroundWindow() == window;
        string during = Describe(Native.GetForegroundWindow());
        Native.DestroyWindow(window);
        Pump(200, null);
        Console.WriteLine("{\"attach\": " + Json(attach) + ", \"took\": " + Json(took) + ", \"held\": " + Json(held) + ", \"before\": " + Quote(before) +
            ", \"during\": " + Quote(during) + ", \"after\": " + Quote(Describe(Native.GetForegroundWindow())) + "}");
        return 0;
    }
}
