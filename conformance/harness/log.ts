/**
 * The server's log, as the tests read it. The server prints one JSON object
 * per entry (`src/server/src/server/logger.rs`); a test matches text against
 * a rendering of it that reads like the line a person would write:
 *
 *   {"timestamp":"…","level":"warn","message":"Sync holdings failed","context":{"itemId":"x"},"error":{"message":"boom",…}}
 *
 * is matched as
 *
 *   Sync holdings failed {"itemId":"x"}
 *     Error: boom
 */

/** One line the server printed. */
export interface LogEntry {
  /** The message, then a space and the context as JSON, then the error's message on a line of its own; a line that is not an entry, as printed. */
  text: string;
  level?: "debug" | "info" | "warn" | "error";
  message?: string;
  context?: Record<string, unknown>;
  error?: { message: string; stack?: string; name: string };
}

/** The entry a printed line holds. A line that is not one (the migration's own line, a panic) has only its `text`. */
export const parseLogLine = (line: string): LogEntry => {
  let parsed: unknown;
  try {
    parsed = JSON.parse(line);
  } catch {
    return { text: line };
  }
  if (typeof parsed !== "object" || parsed === null || typeof (parsed as LogEntry).message !== "string") return { text: line };
  const { level, message, context, error } = parsed as Omit<LogEntry, "text"> & { message: string };
  let text = message;
  if (context) text += ` ${JSON.stringify(context)}`;
  if (error) text += `\n  Error: ${error.message}`;
  return { text, level, message, context, error };
};
