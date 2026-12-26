import { afterEach, describe, expect, it, vi } from "vitest";
import {
  isLikelyAudio,
  MAX_AUDIO_BYTES,
  stageAttachment,
  stageOriginalAttachment,
} from "@/lib/attachments";

function sizedFile(name: string, type: string, size: number): File {
  const file = new File(["x"], name, { type });
  Object.defineProperty(file, "size", { value: size });
  return file;
}

describe("chat image staging", () => {
  const limit = 5 * 1024 * 1024;
  const png = "\x89PNG\r\n\x1a\n";

  function screenshot(size: number, animated = false) {
    const bytes = new Uint8Array(size);
    const chunks = "\0\0\0\rIHDR" + "\0".repeat(17) +
      (animated ? "\0\0\0\x08acTL" : "\0\0\0\x01IDAT");
    bytes.set(Array.from(png + chunks, (c) => c.charCodeAt(0)));
    return new File([bytes], "shot.png", { type: "image/png" });
  }

  function mockImage(result: Blob | null) {
    const bitmap = { width: 3840, height: 2160, close: vi.fn() };
    vi.stubGlobal("createImageBitmap", vi.fn().mockResolvedValue(bitmap));
    const drawImage = vi.fn();
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(
      { drawImage } as unknown as CanvasRenderingContext2D,
    );
    vi.spyOn(HTMLCanvasElement.prototype, "toDataURL").mockReturnValue("preview");
    const encode = vi.spyOn(HTMLCanvasElement.prototype, "toBlob")
      .mockImplementation((callback) => callback(result));
    return { bitmap, drawImage, encode };
  }

  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it("compresses before the old 10 MiB check and stages matching WebP bytes and metadata", async () => {
    const { bitmap, drawImage, encode } = mockImage(new Blob(["webp"], { type: "image/webp" }));
    const invoke = vi.fn().mockResolvedValue({ size: 4 });
    const file = screenshot(2 * limit + 1);
    const staged = await stageAttachment(file, invoke);
    expect(staged).toEqual({ size: 4, previewUrl: "preview" });
    expect(invoke).toHaveBeenCalledWith("attachment_stage", new TextEncoder().encode("webp"), {
      headers: { "content-type": "image/webp", "x-eud-file-name-hex": "73686f742e77656270" },
    });
    expect(file.name).toBe("shot.png");
    expect(encode.mock.instances[0]).toMatchObject({ width: 3840, height: 2160 });
    expect(drawImage).toHaveBeenCalledWith(bitmap, 0, 0);
    expect(bitmap.close).toHaveBeenCalledOnce();
  });

  it.each([null, new Blob(["png"], { type: "image/png" }),
    new Blob([new Uint8Array(101)], { type: "image/webp" })])(
    "keeps the original if encoding fails, falls back to PNG or increases size (%#)",
    async (result) => {
      mockImage(result);
      const invoke = vi.fn().mockResolvedValue({});
      const file = screenshot(100);
      await stageAttachment(file, invoke);
      expect(invoke.mock.calls[0][1]).toEqual(new Uint8Array(await file.arrayBuffer()));
      expect(invoke.mock.calls[0][2].headers["content-type"]).toBe("image/png");
    },
  );

  it("preserves GIF, animated WebP and APNG even when the first frame would be smaller", async () => {
    const { encode } = mockImage(new Blob(["x"], { type: "image/webp" }));
    const invoke = vi.fn().mockResolvedValue({});
    for (const file of [
      new File(["GIF89a"], "a.gif"),
      new File(["RIFF0000WEBPVP8X0000\x02"], "a.webp"),
      screenshot(100, true),
    ]) {
      await stageAttachment(file, invoke);
      expect(invoke.mock.lastCall?.[1]).toEqual(new Uint8Array(await file.arrayBuffer()));
    }
    expect(encode).not.toHaveBeenCalled();
  });

  it("accepts exactly 5 MiB but explains larger results before IPC without resizing", async () => {
    const { encode } = mockImage(new Blob([new Uint8Array(limit + 1)], { type: "image/webp" }));
    const invoke = vi.fn().mockResolvedValue({});
    await stageAttachment(screenshot(limit), invoke);
    await expect(stageAttachment(screenshot(limit + 20), invoke)).rejects.toThrow(/5\s*MiB/);
    expect(invoke).toHaveBeenCalledOnce();
    for (const canvas of encode.mock.instances) {
      expect(canvas).toMatchObject({ width: 3840, height: 2160 });
    }
  });

  it("leaves direct map placement at the original 10 MiB limit", async () => {
    const { encode } = mockImage(null);
    const invoke = vi.fn().mockResolvedValue({});
    await stageOriginalAttachment(screenshot(limit + 1), invoke);
    expect(invoke.mock.calls[0][1].length).toBe(limit + 1);
    expect(encode).not.toHaveBeenCalled();
  });
});

describe("audio attachment staging", () => {
  it("recognizes common audio picker hints without treating arbitrary binary as audio", () => {
    for (const name of [
      "a.wav",
      "a.ogg",
      "a.mp3",
      "a.flac",
      "a.m4a",
      "a.aac",
      "a.wma",
      "a.aiff",
      "a.aif",
      "a.opus",
    ]) {
      expect(isLikelyAudio(new File(["x"], name))).toBe(true);
    }
    expect(isLikelyAudio(new File(["x"], "clip.bin"))).toBe(false);
    expect(isLikelyAudio(new File(["x"], "opaque", { type: "audio/ogg" }))).toBe(
      true,
    );
  });

  it("enforces zero and 64 MiB client bounds before IPC", async () => {
    const invoke = vi.fn();
    await expect(
      stageAttachment(sizedFile("empty.wav", "audio/wav", 0), invoke),
    ).rejects.toThrow("빈 첨부 파일");
    await expect(
      stageAttachment(
        sizedFile("large.flac", "audio/flac", MAX_AUDIO_BYTES + 1),
        invoke,
      ),
    ).rejects.toThrow("64MB");
    expect(invoke).not.toHaveBeenCalled();
  });

  it("keeps audio metadata only and never creates a preview data URL", async () => {
    const descriptor = {
      id: "audio-1",
      name: "effect.ogg",
      mime: "audio/ogg",
      kind: "audio" as const,
      size: 4,
    };
    const invoke = vi.fn().mockResolvedValue(descriptor);
    const staged = await stageAttachment(
      new File(["OggS"], "effect.ogg", { type: "audio/ogg" }),
      invoke,
    );
    expect(staged).toEqual(descriptor);
    expect(staged).not.toHaveProperty("previewUrl");
    expect(invoke).toHaveBeenCalledWith(
      "attachment_stage",
      expect.any(Uint8Array),
      expect.objectContaining({
        headers: expect.objectContaining({ "content-type": "audio/ogg" }),
      }),
    );
  });
});
