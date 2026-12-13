using System;
using System.Runtime.InteropServices;
using System.Threading;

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
