import { invoke } from "@/lib/transport";
import i18n from "@/lib/i18n";
import type { AttachmentDescriptor, ChatAttachment } from "@/lib/protocol";

export const MAX_ATTACHMENTS_PER_TURN = 5;
export class SketchPng extends File {}
export const MAX_IMAGE_BYTES = 10 * 1024 * 1024;
// Claude and transcript-based providers check the file before base64 encoding.
const MAX_CHAT_IMAGE_BYTES = 5 * 1024 * 1024;
export const MAX_TEXT_BYTES = 512 * 1024;
export const MAX_AUDIO_BYTES = 64 * 1024 * 1024;
export const MAX_AUDIO_BYTES_PER_TURN = 128 * 1024 * 1024;

const IMAGE_EXTENSIONS = /\.(?:png|jpe?g|webp|gif)$/i;
const AUDIO_EXTENSIONS = /\.(?:wav|ogg|mp3|flac|m4a|aac|wma|aiff?|opus)$/i;
const FILE_NAME_HEADER = "x-eud-file-name-hex";
const THUMBNAIL_EDGE = 160;

type RawInvoke = typeof invoke;

export function stageAttachment(
  file: File,
  invokeFn: RawInvoke = invoke,
): Promise<ChatAttachment> {
  return stageFile(file, invokeFn, "chat");
}

export function stageOriginalAttachment(
  file: File,
  invokeFn: RawInvoke = invoke,
): Promise<ChatAttachment> {
  return stageFile(file, invokeFn, "original");
}

async function stageFile(
  file: File,
  invokeFn: RawInvoke,
  mode: "chat" | "original",
): Promise<ChatAttachment> {
  const image = isLikelyImage(file);
  const audio = isLikelyAudio(file);
  const limit = image ? MAX_IMAGE_BYTES : audio ? MAX_AUDIO_BYTES : MAX_TEXT_BYTES;
  if (file.size === 0) {
    throw new Error(i18n.t("messages.attachments.empty", { name: file.name }));
  }
  let previewUrl: string | undefined;
  if (image && (mode === "chat" || file.size <= limit)) {
    const bitmap = typeof createImageBitmap === "function"
      ? await createImageBitmap(file).catch(() => undefined)
      : undefined;
    if (bitmap) {
      try {
        previewUrl = await createImageThumbnail(bitmap).catch(() => undefined);
        if (mode === "chat" && !(file instanceof SketchPng)) {
          const upload = await compressChatImage(file, bitmap).catch(() => file);
          if (upload.size <= MAX_CHAT_IMAGE_BYTES) file = upload;
        }
      } finally {
        bitmap.close();
      }
    }
  }
  if (image && mode === "chat" && file.size > MAX_CHAT_IMAGE_BYTES) {
    throw new Error(
      i18n.t("messages.attachments.chatImageTooLarge", { name: file.name }),
    );
  }
  if (file.size > limit) {
    throw new Error(
      image
        ? i18n.t("messages.attachments.imageTooLarge", { name: file.name })
        : audio
          ? i18n.t("messages.attachments.audioTooLarge", { name: file.name })
          : i18n.t("messages.attachments.textTooLarge", { name: file.name }),
    );
  }

  const bytes = new Uint8Array(await file.arrayBuffer());
  const descriptor = await invokeFn<AttachmentDescriptor>(
    "attachment_stage",
    bytes,
    {
      headers: {
        [FILE_NAME_HEADER]: encodeHeaderText(file.name),
        "content-type": safeMime(file.type),
      },
    },
  );
  return previewUrl === undefined ? descriptor : { ...descriptor, previewUrl };
}

export async function discardAttachment(
  id: string,
  invokeFn: RawInvoke = invoke,
): Promise<void> {
  await invokeFn("attachment_discard", { id });
}

export function attachmentErrorMessage(error: unknown): string {
  if (error instanceof Error) return error.message;
  return String(error);
}

export function formatAttachmentSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${Math.ceil(bytes / 1024)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function isLikelyImage(file: File): boolean {
  return file.type.startsWith("image/") || IMAGE_EXTENSIONS.test(file.name);
}

async function isStillImage(file: File): Promise<boolean> {
  const header = new DataView(await file.slice(0, 64 * 1024).arrayBuffer());
  if (header.byteLength < 12) return false;
  if (header.getUint16(0) === 0xffd8 && header.getUint8(2) === 0xff) return true;
  if (header.getUint32(0) === 0x52494646 && header.getUint32(8) === 0x57454250) {
    // RIFF WebP stores the animation flag in the extended VP8X header.
    if (header.byteLength < 21) return false;
    return header.getUint32(12) !== 0x56503858 || (header.getUint8(20) & 2) === 0;
  }
  if (header.getUint32(0) !== 0x89504e47 || header.getUint32(4) !== 0x0d0a1a0a) {
    return false;
  }
  // APNG requires acTL before the first IDAT. Skip large metadata by chunk
  // length and keep the original if the prefix is inconclusive.
  for (let offset = 8; offset + 8 <= header.byteLength;) {
    const type = header.getUint32(offset + 4);
    if (type === 0x6163544c) return false; // acTL
    if (type === 0x49444154) return true; // IDAT
    offset += 12 + header.getUint32(offset);
  }
  return false;
}

async function compressChatImage(file: File, image: ImageBitmap): Promise<File> {
  if (!(await isStillImage(file))) return file;
  const canvas = document.createElement("canvas");
  canvas.width = image.width;
  canvas.height = image.height;
  const context = canvas.getContext("2d");
  if (!context) return file;
  context.drawImage(image, 0, 0);
  for (const quality of [0.94, 0.9]) {
    const blob = await new Promise<Blob | null>((resolve) =>
      canvas.toBlob(resolve, "image/webp", quality),
    );
    if (!blob || blob.type !== "image/webp" || !blob.size) return file;
    if (blob.size > MAX_CHAT_IMAGE_BYTES && file.size > MAX_CHAT_IMAGE_BYTES) continue;
    if (blob.size >= file.size) return file;
    return new File([blob], file.name.replace(/\.[^.]+$/, "") + ".webp", {
      type: blob.type,
      lastModified: file.lastModified,
    });
  }
  return file;
}

/** Whether a file name has an audio extension (for listings without MIME). */
export function isAudioPath(path: string): boolean {
  return AUDIO_EXTENSIONS.test(path);
}

export function isLikelyAudio(file: File): boolean {
  return file.type.startsWith("audio/") || AUDIO_EXTENSIONS.test(file.name);
}

function safeMime(mime: string): string {
  return mime.length > 0 && mime.length <= 127 && /^[\x20-\x7e]+$/.test(mime)
    ? mime
    : "application/octet-stream";
}

function encodeHeaderText(value: string): string {
  let encoded = "";
  for (const byte of new TextEncoder().encode(value)) {
    encoded += byte.toString(16).padStart(2, "0");
  }
  return encoded;
}

async function createImageThumbnail(image: ImageBitmap): Promise<string | undefined> {
  const scale = Math.min(1, THUMBNAIL_EDGE / Math.max(image.width, image.height));
  const width = Math.max(1, Math.round(image.width * scale));
  const height = Math.max(1, Math.round(image.height * scale));
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  const context = canvas.getContext("2d");
  if (context === null) return undefined;
  context.drawImage(image, 0, 0, width, height);
  return canvas.toDataURL("image/webp", 0.72);
}
