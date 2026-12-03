/**
 * The Discord webhook the servers send alarms to.
 *
 * Discord's contract for executing a webhook (`discordContract`, checked
 * before anything else answers): a POST of a JSON body
 * (`Content-Type: application/json`) carrying something to show (`content`
 * or `embeds`), within its limits: an embed's title is at most 256
 * characters and its description at most 4096. A request that breaks it gets
 * Discord's 400 and fails the test as a contract violation (`hub.ts`).
 */
import { jsonResponse, mediaType, type Refusal, type UpstreamHub, type UpstreamRequest } from "./hub";

export const DISCORD_HOST = "discord.com";
export const DISCORD_WEBHOOK_PATH = "/api/webhooks/conformance/token";
export const DISCORD_WEBHOOK_URL = `https://${DISCORD_HOST}${DISCORD_WEBHOOK_PATH}`;

export interface AlarmEmbed {
  title: string;
  description: string;
  color: number;
  timestamp: string;
}

const EMPTY_MESSAGE = (rule: string): Refusal => ({ rule, answer: jsonResponse(400, { message: "Cannot send an empty message", code: 50006 }) });

/** What Discord refuses when a webhook is executed (see the note above). */
export const discordContract = (request: UpstreamRequest): Refusal | undefined => {
  if (!request.path.startsWith("/api/webhooks/")) return undefined;
  if (request.method !== "POST") {
    return { rule: "a webhook is executed with a POST", answer: jsonResponse(405, { message: "405: Method Not Allowed", code: 0 }) };
  }
  if (mediaType(request) !== "application/json") return EMPTY_MESSAGE("Content-Type: application/json");
  const body = request.json as { content?: unknown; embeds?: unknown } | undefined;
  const embeds = Array.isArray(body?.embeds) ? (body.embeds as { title?: unknown; description?: unknown }[]) : [];
  if (!body || typeof body !== "object" || (!body.content && embeds.length === 0)) return EMPTY_MESSAGE("content or embeds");
  const length = (value: unknown) => (typeof value === "string" ? [...value].length : 0);
  for (const [index, embed] of embeds.entries()) {
    for (const [name, limit] of [["title", 256], ["description", 4096]] as const) {
      if (length(embed?.[name]) > limit) {
        return {
          rule: `an embed's ${name} is at most ${limit} characters`,
          answer: jsonResponse(400, {
            message: "Invalid Form Body",
            code: 50035,
            errors: { embeds: { [index]: { [name]: { _errors: [{ code: "BASE_TYPE_MAX_LENGTH", message: `Must be ${limit} or fewer in length.` }] } } } },
          }),
        };
      }
    }
  }
  return undefined;
};

export class FakeDiscord {
  /** The status the webhook answers with; Discord answers 204. */
  status = 204;

  constructor(private readonly hub: UpstreamHub) {
    hub.contract(DISCORD_HOST, discordContract);
    hub.on(DISCORD_HOST, (request) => {
      if (request.method === "POST" && request.path === DISCORD_WEBHOOK_PATH) {
        return new Response(null, { status: this.status });
      }
      return undefined;
    });
  }

  posts(): UpstreamRequest[] {
    return this.hub.seen(DISCORD_HOST, DISCORD_WEBHOOK_PATH);
  }

  /** Every alarm delivered so far, oldest first. */
  alarms(): AlarmEmbed[] {
    return this.posts().flatMap((post) => (post.json as { embeds?: AlarmEmbed[] })?.embeds ?? []);
  }
}
