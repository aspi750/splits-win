export const MAX_VOICE_DURATION_SEC = 90;

export interface RecordedVoiceClip {
  mimeType: string;
  dataBase64: string;
  durationSec: number;
}

export interface VoiceRecorderCallbacks {
  onTick?: (elapsedSec: number) => void;
  onAutoStop?: (clip: RecordedVoiceClip) => void;
  onError?: (message: string) => void;
}

export interface VoiceRecorderSession {
  stop: () => Promise<RecordedVoiceClip | null>;
  cancel: () => void;
}

const MIME_PREFERENCE = [
  "audio/webm;codecs=opus",
  "audio/webm",
  "audio/mp4",
  "audio/ogg;codecs=opus",
  "",
];

export function pickBestAudioMimeType(): string {
  if (typeof MediaRecorder === "undefined" || typeof MediaRecorder.isTypeSupported !== "function") {
    return "";
  }
  for (const candidate of MIME_PREFERENCE) {
    if (!candidate || MediaRecorder.isTypeSupported(candidate)) {
      return candidate;
    }
  }
  return "";
}

export function normalizeBaseMimeType(raw: string): string {
  const base = raw.split(";")[0]?.trim().toLowerCase() ?? "";
  return base || "audio/webm";
}

function blobToBase64(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onloadend = () => {
      if (typeof reader.result !== "string") {
        reject(new Error("Failed to read recorded audio clip."));
        return;
      }
      const commaIdx = reader.result.indexOf(",");
      resolve(commaIdx >= 0 ? reader.result.slice(commaIdx + 1) : reader.result);
    };
    reader.onerror = () => {
      reject(reader.error ?? new Error("Failed to encode recorded audio clip."));
    };
    reader.readAsDataURL(blob);
  });
}

function mapMediaError(err: unknown): string {
  if (err && typeof err === "object" && "name" in err) {
    const name = String((err as { name?: unknown }).name ?? "");
    if (name === "NotAllowedError" || name === "PermissionDeniedError" || name === "SecurityError") {
      return "Microphone permission denied. Allow microphone access in app/system settings and try again.";
    }
    if (name === "NotFoundError" || name === "DevicesNotFoundError") {
      return "No microphone was detected on this device.";
    }
    if (name === "NotReadableError" || name === "TrackStartError") {
      return "Microphone is busy or unavailable in another app.";
    }
  }
  return err instanceof Error ? err.message : String(err);
}

export async function startVoiceRecording(
  callbacks: VoiceRecorderCallbacks = {}
): Promise<VoiceRecorderSession> {
  if (typeof navigator === "undefined" || !navigator.mediaDevices?.getUserMedia) {
    throw new Error("Microphone capture is not supported in this environment.");
  }
  if (typeof MediaRecorder === "undefined") {
    throw new Error("Audio recording (MediaRecorder) is unavailable on this device.");
  }

  let stream: MediaStream;
  try {
    stream = await navigator.mediaDevices.getUserMedia({ audio: true });
  } catch (err) {
    throw new Error(mapMediaError(err));
  }

  const chosenMime = pickBestAudioMimeType();
  let recorder: MediaRecorder;
  try {
    recorder = chosenMime
      ? new MediaRecorder(stream, { mimeType: chosenMime })
      : new MediaRecorder(stream);
  } catch (err) {
    stream.getTracks().forEach((t) => t.stop());
    throw new Error(`Could not initialize audio recorder: ${mapMediaError(err)}`);
  }

  const chunks: Blob[] = [];
  const startedAt = Date.now();
  let settled = false;
  let cancelled = false;
  let timerId: number | null = null;
  let autoStopTriggered = false;
  let stopResolver: ((clip: RecordedVoiceClip | null) => void) | null = null;
  let stopRejecter: ((reason?: unknown) => void) | null = null;

  const cleanupMedia = () => {
    if (timerId !== null) {
      window.clearInterval(timerId);
      timerId = null;
    }
    stream.getTracks().forEach((t) => {
      try {
        t.stop();
      } catch {
        // ignore track stop failure
      }
    });
  };

  recorder.ondataavailable = (ev: BlobEvent) => {
    if (ev.data && ev.data.size > 0) {
      chunks.push(ev.data);
    }
  };

  recorder.onerror = () => {
    cleanupMedia();
    const msg = "Audio recording failed unexpectedly.";
    callbacks.onError?.(msg);
    if (!settled) {
      settled = true;
      stopRejecter?.(new Error(msg));
    }
  };

  recorder.onstop = () => {
    cleanupMedia();
    if (settled) return;
    settled = true;

    if (cancelled) {
      stopResolver?.(null);
      return;
    }

    const durationSec = Math.max(
      1,
      Math.min(MAX_VOICE_DURATION_SEC, Math.round((Date.now() - startedAt) / 1000))
    );
    const rawType = recorder.mimeType || chosenMime || "audio/webm";
    const mimeType = normalizeBaseMimeType(rawType);
    const blob = new Blob(chunks, { type: rawType });
    if (blob.size === 0) {
      const errMsg = "No audio was captured. Please try speaking closer to the mic.";
      if (autoStopTriggered) {
        callbacks.onError?.(errMsg);
      }
      stopRejecter?.(new Error(errMsg));
      return;
    }

    void blobToBase64(blob)
      .then((dataBase64) => {
        const clip: RecordedVoiceClip = { mimeType, dataBase64, durationSec };
        if (autoStopTriggered && !stopResolver) {
          callbacks.onAutoStop?.(clip);
        }
        stopResolver?.(clip);
      })
      .catch((err) => {
        const msg = err instanceof Error ? err.message : String(err);
        if (autoStopTriggered) {
          callbacks.onError?.(msg);
        }
        stopRejecter?.(err);
      });
  };

  recorder.start(250);
  callbacks.onTick?.(0);

  timerId = window.setInterval(() => {
    const elapsed = Math.min(
      MAX_VOICE_DURATION_SEC,
      Math.floor((Date.now() - startedAt) / 1000)
    );
    callbacks.onTick?.(elapsed);
    if (elapsed >= MAX_VOICE_DURATION_SEC && !autoStopTriggered) {
      autoStopTriggered = true;
      if (recorder.state !== "inactive") {
        recorder.stop();
      }
    }
  }, 250);

  return {
    stop: () => {
      if (settled) {
        return Promise.resolve(null);
      }
      return new Promise<RecordedVoiceClip | null>((resolve, reject) => {
        stopResolver = resolve;
        stopRejecter = reject;
        if (recorder.state === "inactive") {
          cleanupMedia();
          resolve(null);
        } else {
          recorder.stop();
        }
      });
    },
    cancel: () => {
      cancelled = true;
      if (recorder.state !== "inactive") {
        recorder.stop();
      } else {
        cleanupMedia();
      }
    },
  };
}
