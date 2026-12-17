import { useCallback, useEffect, useId, useState, Dispatch, SetStateAction, useRef } from "react";
import { Dictionary } from "client";

const parseMap = (s: string) => new Map(JSON.parse(s));
const parseDictionary = (s: string) => new Dictionary(JSON.parse(s));
const stringifyMap = (m: Map<unknown, unknown>) => JSON.stringify([...m]);

/** Fired on `window` when `writeLocalStorage` changes a key. */
const LOCAL_STORAGE_WRITE = "localstoragewrite";

interface LocalStorageWrite {
  key: string;
  /** The `useLocalStorageState` that wrote it, which already holds the value. */
  writer?: string;
}

/**
 * Stores `value` under `key` and, if that changed what was stored, tells
 * every `useLocalStorageState` reading that key in this tab. Two panes side
 * by side can read the same key (a budget's settings arrange the categories
 * its detail page lists), and the one that didn't write would otherwise show
 * the old value until it remounts.
 */
export const writeLocalStorage = (key: string, value: string, writer?: string) => {
  if (window.localStorage.getItem(key) === value) return;
  window.localStorage.setItem(key, value);
  // Afterwards: writes happen inside state updates, where updating another
  // component isn't allowed.
  queueMicrotask(() => {
    const detail: LocalStorageWrite = { key, writer };
    window.dispatchEvent(new CustomEvent(LOCAL_STORAGE_WRITE, { detail }));
  });
};

/**
 * What a key-keyed state must hold after a render, given the key it was
 * last synced to. `null` when the key is unchanged, so the caller leaves
 * its state alone; otherwise the new key and the value read for it.
 *
 * The state IS whatever is stored under `key`, so a caller that swaps
 * keys while mounted must see the new key's value — otherwise the
 * previous key's value stays on screen and the next write carries it
 * into the new slot.
 *
 * Split out of the hook so the decision is exercisable without a
 * rendered-hook harness.
 */
export const nextStoredValue = <T>(
  previousKey: string,
  key: string,
  read: (k: string) => T,
): { key: string; value: T } | null => {
  if (previousKey === key) return null;
  return { key, value: read(key) };
};

export const useLocalStorageState = <T>(key: string, initialValue: T) => {
  const isMap = key.indexOf("map_") === 0;
  const isDictionary = key.indexOf("dictionary_") === 0;
  const parse = isMap ? parseMap : isDictionary ? parseDictionary : JSON.parse;

  const read = (k: string): T => {
    try {
      const item = window.localStorage.getItem(k);
      return item ? parse(item) : initialValue;
    } catch (error) {
      console.error(error);
      return initialValue;
    }
  };

  const [storedValue, setStoredValue] = useState<T>(() => read(key));

  // Assigned during render (React's documented way to reset state on a
  // changed input) rather than in an effect, so the new key's value is
  // never painted a frame late.
  //
  // The previous key is held in state, not a ref, precisely because the
  // app renders under StrictMode on a concurrent root: a ref mutation
  // survives a render React abandons, while the queued state update does
  // not — a ref guard could therefore be marked "already handled" for a
  // render that never committed and never resync at all.
  const [previousKey, setPreviousKey] = useState(key);
  const resync = nextStoredValue(previousKey, key, read);
  if (resync) {
    setPreviousKey(resync.key);
    setStoredValue(resync.value);
  }

  const stringify = isMap || isDictionary ? stringifyMap : JSON.stringify;
  const instance = useId();

  const setValue: Dispatch<SetStateAction<T>> = useCallback(
    (value) => {
      try {
        setStoredValue((oldValue: T) => {
          const valueToStore = value instanceof Function ? value(oldValue) : value;
          writeLocalStorage(key, stringify(valueToStore), instance);
          return valueToStore;
        });
      } catch (error) {
        console.error(error);
      }
    },
    [setStoredValue, key, stringify, instance],
  );

  // Another reader of this key wrote to it: take what it wrote. Keeping the
  // same value when it's already held lets readers that write back what they
  // read settle instead of re-rendering for ever.
  useEffect(() => {
    const onWrite = (event: Event) => {
      const { detail } = event as CustomEvent<LocalStorageWrite>;
      if (detail.key !== key || detail.writer === instance) return;
      setStoredValue((oldValue) => {
        try {
          const item = window.localStorage.getItem(key);
          if (item === null || item === stringify(oldValue)) return oldValue;
          return parse(item);
        } catch (error) {
          console.error(error);
          return oldValue;
        }
      });
    };
    window.addEventListener(LOCAL_STORAGE_WRITE, onWrite);
    return () => window.removeEventListener(LOCAL_STORAGE_WRITE, onWrite);
  }, [key, parse, stringify, instance]);

  return [storedValue, setValue] as const;
};

export const stateMemory = new Map<string, unknown>();

/**
 * Sibling of `useLocalStorageState`, deliberately WITHOUT its
 * key-change resync: no caller today reaches a render where `key`
 * differs from the previous one, because the ids their template-literal
 * keys interpolate (`graph_svgWidth_${memoryKey}`, the `Bar` family) are
 * fixed for the lifetime of the instance that reads them — same-path navigation
 * replaces the list rather than re-pointing a mounted row at another id.
 *
 * That is a property of the current callers, NOT one React enforces:
 * several of them (`Graph`'s line / area / point elements, the `Bar`
 * family) sit under a positional React `key` with the id only in
 * `memoryKey`, so nothing would remount them if an id ever did change
 * under a mounted instance. A caller that varies its key on a mounted
 * component needs `nextStoredValue` wired in here, the way
 * `useLocalStorageState` wires it above.
 */
export const useMemoryState = <T>(key: string | undefined, initialValue: T) => {
  const [state, _setState] = useState<T>(() => {
    if (key && stateMemory.has(key)) return stateMemory.get(key) as T;
    else return initialValue instanceof Function ? initialValue() : initialValue;
  });

  const setState: Dispatch<SetStateAction<T>> = useCallback(
    (nextState) => {
      _setState((oldState) => {
        const newState = nextState instanceof Function ? nextState(oldState) : nextState;
        if (key) stateMemory.set(key, newState);
        return newState;
      });
    },
    [key],
  );

  return [state, setState] as const;
};

export const useDebounce = () => {
  const timeout = useRef<NodeJS.Timeout | null>(null);

  useEffect(() => {
    return () => {
      if (timeout.current) clearTimeout(timeout.current);
    };
  }, []);

  const debounce = useCallback((callback: () => void, delay = 50) => {
    if (timeout.current) clearTimeout(timeout.current);
    timeout.current = setTimeout(callback, delay);
  }, []);

  return debounce;
};

export const useThrottle = () => {
  const timeout = useRef<NodeJS.Timeout | null>(null);
  const timestamp = useRef<number | null>(null);
  const callbackStack = useRef<(() => void) | null>(null);

  useEffect(() => {
    return () => {
      if (timeout.current) clearTimeout(timeout.current);
      callbackStack.current = null;
    };
  }, []);

  const throttle = useCallback((callback: () => void, threshold = 5000) => {
    callbackStack.current = callback;
    const now = Date.now();
    const latest = timestamp.current;
    const delay = threshold - (now - (latest || 0));
    if (latest && delay > 0) {
      if (timeout.current) clearTimeout(timeout.current);
      timeout.current = setTimeout(() => {
        if (callbackStack.current) callbackStack.current();
      }, delay);
      return;
    }
    timestamp.current = now;
    callbackStack.current();
  }, []);

  return throttle;
};
