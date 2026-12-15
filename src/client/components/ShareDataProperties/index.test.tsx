import { afterEach, describe, expect, it } from "bun:test";
import { act, cleanup, fireEvent, screen } from "@testing-library/react";
import type { Sharing } from "client/common";
import { Data, PATH, globalData } from "client";
import {
  buildContext,
  buildRouter,
  renderWithContext,
  resetDom,
  stubFetch,
  type FetchStubRoute,
  type RouterCalls,
} from "test-render";
import { ShareDataProperties } from ".";

const ME = { user_id: "u-me", username: "me" };
const CAT = { user_id: "u-cat", username: "cat" };
const NOBODY: Sharing = { members: [], invitations: [] };

/** Button labels are set with non-breaking spaces, which an accessible name keeps. */
const nb = (label: string) => label.replace(/ /g, " ");

let fetchStub: ReturnType<typeof stubFetch> | undefined;

afterEach(() => {
  cleanup();
  fetchStub?.restore();
  fetchStub = undefined;
  globalData.update(new Data());
  resetDom();
});

/** Lets the debounced refetches that follow an action run and settle. */
const settle = () =>
  act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 150));
  });

interface Rendered {
  /** `"METHOD url"` for every request, in order. */
  requests: () => string[];
  /** The JSON bodies sent, in order. */
  bodies: unknown[];
  /** The sharing state the app holds after whatever refetches ran. */
  sharing: () => Sharing;
  navigation: RouterCalls;
}

const renderPage = (routes: FetchStubRoute[] = [], user = ME): Rendered => {
  fetchStub = stubFetch(routes);
  const bodies: unknown[] = [];
  const stubbed = globalThis.fetch;
  globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
    if (typeof init?.body === "string") bodies.push(JSON.parse(init.body));
    return stubbed(input, init);
  }) as typeof globalThis.fetch;

  let data = new Data({ sharing: NOBODY });
  globalData.update(data);
  const { router, calls } = buildRouter(PATH.SHARE_DATA);
  renderWithContext(
    <ShareDataProperties />,
    buildContext({
      user,
      data,
      router,
      setData: (next) => {
        data = typeof next === "function" ? next(data) : next;
        globalData.update(data);
      },
    }),
  );
  return {
    requests: () => fetchStub!.calls.requests.map(({ method, url }) => `${method} ${url}`),
    bodies,
    sharing: () => data.sharing,
    navigation: calls,
  };
};

const input = () =>
  screen.getByLabelText("Username or email address to share data with") as HTMLInputElement;
const sendButton = () =>
  screen.getByRole("button", { name: nb("Send Invitation") }) as HTMLButtonElement;

describe("ShareDataProperties", () => {
  it("is one section: what sharing means, who to invite, and the button to send", () => {
    const { container } = renderWithContext(
      <ShareDataProperties />,
      buildContext({ user: ME, data: new Data({ sharing: NOBODY }) }),
    );
    expect(screen.getByText("Share Data")).toBeTruthy();
    const rows = [...container.querySelectorAll(".property > .row")];
    expect(rows).toHaveLength(3);
    expect(rows[0].textContent).toContain("Whoever accepts sees and edits everything here");
    expect(rows[0].textContent).toContain("in the next 30 days");
    expect(rows[1].querySelector("input")).toBe(input());
    expect(rows[2].querySelector("button")).toBe(sendButton());
  });

  it("shows the demo account nothing", () => {
    renderPage([], { user_id: ME.user_id, username: "demo" });
    expect(screen.queryByText("Share Data")).toBeNull();
  });

  it("does not offer to send a blank username", () => {
    renderPage();
    expect(sendButton().disabled).toBe(true);
    fireEvent.change(input(), { target: { value: "   " } });
    expect(sendButton().disabled).toBe(true);
  });

  it("sends an invitation to the trimmed username, then closes the page", async () => {
    const invitation = { invitation_id: "inv-4", inviter: ME, invitee: CAT };
    const afterwards: Sharing = { members: [], invitations: [invitation] };
    const rendered = renderPage([
      { path: "/api/sharing/invitation", response: { status: "success", body: { invitation } } },
      { path: "/api/sharing", response: { status: "success", body: afterwards } },
    ]);
    fireEvent.change(input(), { target: { value: "  cat " } });
    expect(sendButton().disabled).toBe(false);
    fireEvent.click(sendButton());
    await settle();

    expect(rendered.requests()).toEqual(["POST /api/sharing/invitation", "GET /api/sharing"]);
    expect(rendered.bodies).toEqual([{ username: "cat" }]);
    expect(rendered.sharing()).toEqual(afterwards);
    expect(rendered.navigation.back).toBe(1);
  });

  it("sends text with an @ in it as an email address", async () => {
    const invitation = {
      invitation_id: "inv-5",
      inviter: ME,
      invitee: { email: "friend@example.com" },
      expires_at: "2099-12-22T12:00:00.000Z",
    };
    const rendered = renderPage([
      { path: "/api/sharing/invitation", response: { status: "success", body: { invitation } } },
      { path: "/api/sharing", response: { status: "success", body: NOBODY } },
    ]);
    fireEvent.change(input(), { target: { value: " Friend@Example.com " } });
    fireEvent.click(sendButton());
    await settle();

    expect(rendered.bodies).toEqual([{ email: "Friend@Example.com" }]);
    expect(rendered.navigation.back).toBe(1);
  });

  it("stays open, keeps what was typed and says why when the invitation is refused", async () => {
    const rendered = renderPage([
      {
        path: "/api/sharing/invitation",
        response: { status: "failed", message: "No user has that username." },
      },
    ]);
    fireEvent.change(input(), { target: { value: "nobody" } });
    fireEvent.click(sendButton());
    await settle();

    expect(screen.getByText("No user has that username.")).toBeTruthy();
    expect(input().value).toBe("nobody");
    expect(rendered.requests()).toEqual(["POST /api/sharing/invitation"]);
    expect(rendered.navigation.back).toBe(0);
  });
});
