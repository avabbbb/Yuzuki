import { memo, useCallback, useRef } from "react";
import type { MouseEvent } from "react";
import { pushedLabel } from "./regenerate";
import type { DubPlacement, Segment } from "./types";

// The sentence timeline. Playback ticks change only which row is "playing",
// so rows are memoized and re-render only when their own props change; a
// 2,000-sentence work no longer re-renders every row four times a second.

type Placement = Pick<DubPlacement, "drift_ms" | "flags">;

export function formatTime(value: number) {
  const total = Math.max(0, Math.floor(value || 0));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  if (hours) {
    return `${hours}:${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
  }
  return `${minutes}:${String(seconds).padStart(2, "0")}`;
}

/** Index of the segment containing `ms` in start-sorted rows, or -1. */
export function segmentIndexAt(segments: Segment[], ms: number) {
  let lo = 0;
  let hi = segments.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    const row = segments[mid];
    if (ms < row.start_ms) hi = mid - 1;
    else if (ms >= row.end_ms) lo = mid + 1;
    else return mid;
  }
  // Overlapping or locally re-timed rows: a plain scan is still cheap.
  return segments.findIndex((row) => ms >= row.start_ms && ms < row.end_ms);
}

const SegmentRow = memo(function SegmentRow({
  segment,
  selected,
  playing,
  translationHidden,
  placement,
  onChoose,
}: {
  segment: Segment;
  selected: boolean;
  playing: boolean;
  translationHidden: boolean;
  placement: Placement | undefined;
  onChoose: (segment: Segment) => void;
}) {
  return (
    <button
      className={["segment", selected ? "active" : "", playing ? "playing" : ""].filter(Boolean).join(" ")}
      onClick={() => onChoose(segment)}
    >
      <span className="time">{formatTime(segment.start_ms / 1000)}</span>
      <span className="segment-copy">
        <strong>{segment.source_text || "Untitled segment"}</strong>
        <small>
          {!segment.translated_text
            ? "No translation yet"
            : translationHidden
              ? "Hold H to show translation"
              : segment.translated_text}
        </small>
        {segment.dub_pushed_ms > 0 && (
          <span
            className="state-badge pushed-badge"
            title={`Dub ${pushedLabel(segment.dub_pushed_ms)} after regenerating an earlier sentence. Preview it or press OK in the Inspector to clear.`}
          >
            Pushed +{(segment.dub_pushed_ms / 1000).toFixed(1)}s
          </span>
        )}
        {placement?.flags.includes("drift_exceeded") && (
          <span
            className="state-badge drift-badge"
            title="Dub starts too late after this sentence. Shorten the translation or skip this sentence's dub."
          >
            Dub drift +{(placement.drift_ms / 1000).toFixed(1)}s
          </span>
        )}
      </span>
    </button>
  );
});

export default memo(function SegmentList({
  segments,
  selectedId,
  playingId,
  translationHidden,
  placements,
  onChoose,
  onMouseUp,
}: {
  segments: Segment[];
  selectedId: number | null;
  playingId: number | null;
  translationHidden: boolean;
  placements: Map<number, Placement>;
  onChoose: (segment: Segment) => void;
  onMouseUp: (event: MouseEvent<HTMLDivElement>) => void;
}) {
  // Parent callbacks may change identity every tick; rows get a stable one.
  const chooseRef = useRef(onChoose);
  chooseRef.current = onChoose;
  const mouseUpRef = useRef(onMouseUp);
  mouseUpRef.current = onMouseUp;
  const choose = useCallback((segment: Segment) => chooseRef.current(segment), []);
  return (
    <div className="segments" title="Select a word to look it up" onMouseUp={(event) => mouseUpRef.current(event)}>
      {segments.map((segment) => (
        <SegmentRow
          key={segment.id}
          segment={segment}
          selected={selectedId === segment.id}
          playing={playingId === segment.id}
          translationHidden={translationHidden}
          placement={placements.get(segment.id)}
          onChoose={choose}
        />
      ))}
      {!segments.length && (
        <div className="empty-state">
          <strong>No sentence timeline yet</strong>
          <span>ASR providers and subtitle import will populate canonical Segments.</span>
        </div>
      )}
    </div>
  );
});
