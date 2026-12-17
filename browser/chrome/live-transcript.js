// Display grouping mirrors the desktop companion. Cursors continue to count raw captions.
export function transcriptParagraphs(captions) {
  const ordered = [...captions].sort((a, b) =>
    a.atMs - b.atMs || a.endMs - b.endMs || Number(b.mic) - Number(a.mic)
  );
  const paragraphs = [];
  for (const caption of ordered) {
    const text = caption.text.trim();
    if (!text) continue;
    const count = [...text].length;
    const last = paragraphs.at(-1);
    if (last && last.mic === caption.mic && last.speaker === caption.speaker
        && caption.atMs - last.endMs <= 1500
        && last.characters + 1 + count <= 280) {
      last.text += " " + text;
      last.endMs = Math.max(last.endMs, caption.endMs);
      last.starts.push(caption.atMs);
      last.characters += 1 + count;
    } else {
      paragraphs.push({ mic: caption.mic, speaker: caption.speaker, starts: [caption.atMs], endMs: caption.endMs, text, characters: count });
    }
  }
  return paragraphs;
}

export function captionSpeaker(spans, start, end) {
  const duration = Math.max(1, end - start);
  // Spans arrive sorted and disjoint. Skip earlier windows on long calls.
  let lo = 0, hi = spans.length;
  while (lo < hi) {
    const mid = Math.floor((lo + hi) / 2);
    if (spans[mid].endMs <= start) lo = mid + 1;
    else hi = mid;
  }
  const totals = new Map();
  for (let i = lo; i < spans.length && spans[i].startMs < end; i++) {
    const { speaker, startMs, endMs } = spans[i];
    const total = (totals.get(speaker) ?? 0) + Math.min(end, endMs) - Math.max(start, startMs);
    if (total * 5 >= duration * 3) return speaker;
    totals.set(speaker, total);
  }
}
