import { ArrowLeftIcon, ArrowRightIcon } from "client/components";

export interface PaneStep {
  /** What the page it shows is called (`PANE_LABELS`). */
  label: string;
  onClick: () => void;
}

/**
 * The pane back button: shows the page just left of the ones on screen.
 * It sits in the leftmost pane, and only while a page is hidden there.
 * Not history back — it moves the view over the open pages and closes
 * nothing (see `getPaneWindow`).
 */
export const PaneBackButton = ({ label, onClick }: PaneStep) => (
  <button
    className="paneStep paneBack"
    aria-label={`Show ${label}`}
    title={`Show ${label}`}
    onClick={onClick}
  >
    <ArrowLeftIcon size={14} />
  </button>
);

/**
 * Its mirror in the rightmost pane: brings back a page the back button
 * moved off screen to the right.
 */
export const PaneForwardButton = ({ label, onClick }: PaneStep) => (
  <button
    className="paneStep paneForward"
    aria-label={`Show ${label}`}
    title={`Show ${label}`}
    onClick={onClick}
  >
    <ArrowRightIcon size={14} />
  </button>
);
