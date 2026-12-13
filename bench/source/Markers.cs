// The marker strip: the top 48 rows of every frame, 64x2 blocks of black or
// white that carry the present's number, the scene frame it shows and the
// audio clock, with a checksum. The layout is `encodeMarkers` in
// bench/lib/scene.cjs; the self-test checks that the two agree.

using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

static partial class Program
{
    const int MarkW = 40, MarkH = 24, MarkColumns = 64, MarkCount = 128;
    static readonly byte[] markBits = new byte[MarkCount];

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

    // Fills `markBits` for one frame. A negative audio clock means "not known".
    static void MarkerBits(int counter, int sceneIndex, long audioMs)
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
    }

    // A texture holding one black block and one white block side by side;
    // a frame's strip is 128 copies from it.
    static IntPtr MarkerBlocks(Screen screen)
    {
        byte[] blocks = new byte[MarkW * 2 * MarkH * 4];
        for (int y = 0; y < MarkH; y++)
        {
            for (int x = 0; x < MarkW * 2; x++)
            {
                int o = (y * MarkW * 2 + x) * 4;
                byte v = x >= MarkW ? (byte)255 : (byte)0;
                blocks[o] = v; blocks[o + 1] = v; blocks[o + 2] = v; blocks[o + 3] = 255;
            }
        }
        GCHandle pin = GCHandle.Alloc(blocks, GCHandleType.Pinned);
        IntPtr texture = Immutable(screen, MarkW * 2, MarkH, pin.AddrOfPinnedObject());
        pin.Free();
        return texture;
    }

    static void DrawMarkers(Gfx.CopyRegionFn copy, IntPtr context, IntPtr back, IntPtr blocks, int counter, int sceneIndex, long audioMs)
    {
        MarkerBits(counter, sceneIndex, audioMs);
        Gfx.Box box = new Gfx.Box();
        box.Bottom = (uint)MarkH; box.Back = 1;
        for (int i = 0; i < MarkCount; i++)
        {
            box.Left = markBits[i] != 0 ? (uint)MarkW : 0u;
            box.Right = box.Left + (uint)MarkW;
            copy(context, back, 0, (uint)((i % MarkColumns) * MarkW), (uint)((i / MarkColumns) * MarkH), 0, blocks, 0, ref box);
        }
    }

    // BenchSource markers --counter N --scene N --audio-ms N: the 128 bits
    // as a line of 0s and 1s.
    static int Markers(Dictionary<string, List<string>> options)
    {
        MarkerBits(Number(options, "counter", 0), Number(options, "scene", 0), Number(options, "audio-ms", -1));
        StringBuilder line = new StringBuilder(MarkCount);
        foreach (byte bit in markBits) line.Append(bit != 0 ? '1' : '0');
        Console.WriteLine(line);
        return 0;
    }
}
