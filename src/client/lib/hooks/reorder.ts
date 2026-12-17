import {
  Dispatch,
  DragEventHandler,
  MouseEventHandler,
  PointerEventHandler,
  RefObject,
  TouchEventHandler,
  SetStateAction,
  useEffect,
  useRef,
  useState,
} from "react";

interface ReorderHelper {
  onDragStart: DragEventHandler;
  onDragEnter: DragEventHandler;
  onDragEnd: DragEventHandler;
  onGotPointerCapture: PointerEventHandler;
  onPointerEnter: PointerEventHandler;
  onTouchHandleStart: TouchEventHandler;
  onTouchHandleEnd: TouchEventHandler;
  isDragging: boolean;
  /**
   * This variable can be used to prevent unexpected click event firing after
   * reordering is performed. Such cases were found during testing and it's
   * potentially a browser bug.
   */
  isClickAllowed: boolean;
}

let dragStartItem: string | undefined;
/** The group of the row being dragged: rows reorder only among their own group. */
let dragStartGroup: string | undefined;
let reorderThrottliing = false;
let touching = false;
let isClickAllowed = true;

/**
 * Compare two ids by their positions in a persisted order list, for
 * `Array.prototype.sort`. Ids absent from the list sort last (keeping
 * their existing relative order), so a first paint matches the settled
 * order the effect converges to — an unknown id never jumps ahead of
 * the user's saved order. Note the sentinel is -1: `indexOf` never
 * returns `undefined`, so a guard on `undefined` is dead code.
 */
export const compareByOrder = (order: string[], a: string, b: string) => {
  const indexA = order.indexOf(a);
  const indexB = order.indexOf(b);
  if (indexA === -1 && indexB === -1) return 0;
  if (indexA === -1) return 1;
  if (indexB === -1) return -1;
  return indexA - indexB;
};

/**
 * The order with `id` moved to where `targetId` stands, as dragging one row
 * onto another does: the rows between them shift by one toward where `id`
 * was. The order is returned as it is when either id is not in it.
 */
export const moveInOrder = (order: string[], id: string, targetId: string) => {
  const from = order.indexOf(id);
  const to = order.indexOf(targetId);
  if (from === -1 || to === -1 || from === to) return order;
  const moved = [...order];
  moved.splice(from, 1);
  moved.splice(to, 0, id);
  return moved;
};

/**
 * Drag-and-drop reordering by a handle. `group` names the list the row is
 * in, when lists nest: a row dragged over a row of another list, such as a
 * section over one of another section's categories, leaves that list alone
 * and moves among its own, where the event reaches them.
 */
export const useReorder = (
  dataId: string,
  onSetOrder?: Dispatch<SetStateAction<string[]>>,
  group?: string
): ReorderHelper => {
  const [isDragging, setIsDragging] = useState(false);

  const startDragging = () => {
    if (!onSetOrder) return;
    dragStartItem = dataId;
    dragStartGroup = group;
    setIsDragging(true);
  };

  const finishDragging = () => {
    if (!onSetOrder) return;
    dragStartItem = undefined;
    dragStartGroup = undefined;
    setIsDragging(false);
  };

  const reorderItems = () => {
    if (!onSetOrder || !dragStartItem || dragStartItem === dataId || reorderThrottliing) return;
    if (dragStartGroup !== group) return;

    // Throttling is implemented because redordering differently sized elements can
    // cause another "mouseenter" or "pointerenter" event, resulting in elements
    // infinitely getting reordered in some use cases.
    reorderThrottliing = true;
    setTimeout(() => {
      reorderThrottliing = false;
    }, 100);

    if (touching) isClickAllowed = false;

    const item = dragStartItem;
    onSetOrder((oldOrder) => moveInOrder(oldOrder, item, dataId));
  };

  const onDragStart: DragEventHandler = (e) => {
    e.dataTransfer.effectAllowed = "move";
    startDragging();
  };

  const onDragEnter: DragEventHandler = (e) => {
    e.preventDefault();
    e.dataTransfer.dropEffect = "move";
    reorderItems();
  };

  const onTouchHandleStart: TouchEventHandler = () => {
    touching = true;
    startDragging();
  };
  const onTouchHandleEnd: TouchEventHandler = () => {
    touching = false;
    setTimeout(() => {
      isClickAllowed = true;
    }, 500);
    finishDragging();
  };

  const onGotPointerCapture: PointerEventHandler = (e) => {
    // This is needed to detect "pointerenter" event with touch input. By default,
    // browsers "capture" the pointer at the first touch so sliding the finger into
    // another element is not detected as an event.
    (e.target as HTMLElement).releasePointerCapture(e.pointerId);
  };

  return {
    isClickAllowed,
    isDragging,
    onDragStart,
    onDragEnd: finishDragging,
    onDragEnter,
    onTouchHandleStart,
    onTouchHandleEnd,
    onGotPointerCapture,
    onPointerEnter: reorderItems,
  };
};

/** How long a press holds still before its row lifts to be reordered. */
export const LONG_PRESS_MS = 500;

/** How far, in pixels, a press may drift and still count as holding still. */
export const PRESS_SLOP = 8;

/** The press under way, if any: one pointer reorders one list at a time. */
let press: { row: HTMLElement; end: () => void } | undefined;
/** The id of the row lifted by the press, while it is lifted. */
let liftedId: string | undefined;
/** Set when a row lifts, so letting go of it does not also open it. */
let suppressClick = false;

interface LongPressReorder<E extends HTMLElement> {
  ref: RefObject<E>;
  /** Spread onto the row; empty when the row cannot be reordered. */
  rowProps: {
    "data-reorder-id"?: string;
    onPointerDown?: PointerEventHandler<E>;
    onClickCapture?: MouseEventHandler<E>;
    onContextMenu?: MouseEventHandler<E>;
  };
  isDragging: boolean;
}

/**
 * Reorders a list without a handle: press and hold a row until it lifts,
 * then move it among its siblings; letting go puts it down. A press that
 * moves before it lifts is a scroll, and one let go before it lifts is a
 * click, so the row stays a plain row to everything else.
 *
 * Rows are told apart by `data-reorder-id` and must share a parent.
 */
export const useLongPressReorder = <E extends HTMLElement = HTMLDivElement>(
  dataId: string,
  onSetOrder?: Dispatch<SetStateAction<string[]>>,
): LongPressReorder<E> => {
  const [isDragging, setIsDragging] = useState(false);
  const ref = useRef<E>(null);
  const canReorder = !!onSetOrder;

  useEffect(() => {
    const row = ref.current;
    if (!row || !canReorder) return;
    // A browser decides when a touch starts whether its moves can stop the
    // page from scrolling, so this listener is in place, not passive, from
    // the start. It only cancels a move while a row is lifted.
    const onTouchMove = (e: TouchEvent) => {
      if (liftedId !== undefined && e.cancelable) e.preventDefault();
    };
    row.addEventListener("touchmove", onTouchMove, { passive: false });
    return () => {
      row.removeEventListener("touchmove", onTouchMove);
      if (press?.row === row) press.end();
    };
  }, [canReorder]);

  if (!onSetOrder) return { ref, rowProps: {}, isDragging: false };

  const onPointerDown: PointerEventHandler<E> = (e) => {
    suppressClick = false;
    if (!e.isPrimary || e.button !== 0) return;
    press?.end();

    const row = e.currentTarget;
    const { pointerId, clientX: startX, clientY: startY } = e;
    let isLifted = false;
    let overId = dataId;

    const lift = () => {
      isLifted = true;
      liftedId = dataId;
      suppressClick = true;
      setIsDragging(true);
      navigator.vibrate?.(10);
    };
    const timer = window.setTimeout(lift, LONG_PRESS_MS);

    const onMove = (ev: PointerEvent) => {
      if (ev.pointerId !== pointerId) return;
      if (!isLifted) {
        if (Math.hypot(ev.clientX - startX, ev.clientY - startY) > PRESS_SLOP) end();
        return;
      }
      const over = document
        .elementFromPoint(ev.clientX, ev.clientY)
        ?.closest<HTMLElement>("[data-reorder-id]");
      if (!over || over.parentElement !== row.parentElement) return;
      const id = over.dataset.reorderId;
      // Once per row entered: rows of different heights that swap would
      // otherwise swap back under a pointer that has not moved on.
      if (!id || id === overId) return;
      overId = id;
      if (id !== dataId) onSetOrder((order) => moveInOrder(order, dataId, id));
    };
    const onUp = (ev: PointerEvent) => {
      if (ev.pointerId === pointerId) end();
    };
    const end = () => {
      window.clearTimeout(timer);
      document.removeEventListener("pointermove", onMove);
      document.removeEventListener("pointerup", onUp);
      document.removeEventListener("pointercancel", onUp);
      if (isLifted) {
        liftedId = undefined;
        setIsDragging(false);
      }
      if (press?.end === end) press = undefined;
    };

    document.addEventListener("pointermove", onMove);
    document.addEventListener("pointerup", onUp);
    document.addEventListener("pointercancel", onUp);
    press = { row, end };
  };

  const onClickCapture: MouseEventHandler<E> = (e) => {
    if (!suppressClick) return;
    suppressClick = false;
    e.stopPropagation();
    e.preventDefault();
  };

  // A held touch opens the context menu on some phones; holding is ours.
  const onContextMenu: MouseEventHandler<E> = (e) => {
    if (press) e.preventDefault();
  };

  return {
    ref,
    rowProps: {
      "data-reorder-id": dataId,
      onPointerDown,
      onClickCapture,
      onContextMenu,
    },
    isDragging,
  };
};
