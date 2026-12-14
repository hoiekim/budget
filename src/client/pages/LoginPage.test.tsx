import { afterEach, describe, expect, it, spyOn } from "bun:test";
import { StrictMode } from "react";
import { cleanup, fireEvent, screen } from "@testing-library/react";
import { PATH } from "client";
import { buildContext, buildRouter, renderWithContext, resetDom } from "test-render";
import { LoginPage, consentReturnTo } from "./LoginPage";

afterEach(() => {
  cleanup();
  resetDom();
});

const render = (sso: { enabled: boolean; localLogin: boolean }, params = new URLSearchParams()) =>
  renderWithContext(<LoginPage />, buildContext({ sso, router: buildRouter(PATH.LOGIN, params).router }));

const hasPasswordForm = () => document.querySelector('input[name="password"]') !== null;
const ssoButton = () => screen.queryByRole("button", { name: "Sign in with SSO" });

describe("LoginPage", () => {
  it("with single sign-on off, shows the password form and nothing else", () => {
    render({ enabled: false, localLogin: true });
    expect(hasPasswordForm()).toBe(true);
    expect(ssoButton()).toBeNull();
    expect(document.querySelector(".LoginPage-error")).toBeNull();
  });

  it("with single sign-on only, offers SSO and hides the password form", () => {
    render({ enabled: true, localLogin: false });
    expect(ssoButton()).not.toBeNull();
    expect(hasPasswordForm()).toBe(false);
  });

  it("with AUTH_LOCAL_LOGIN, offers both", () => {
    render({ enabled: true, localLogin: true });
    expect(ssoButton()).not.toBeNull();
    expect(hasPasswordForm()).toBe(true);
  });

  it("signing in with SSO leaves the app for the provider, coming back to the budgets", () => {
    const assign = spyOn(window.location, "assign").mockImplementation(() => {});
    try {
      render({ enabled: true, localLogin: false });
      fireEvent.click(ssoButton()!);
      expect(assign.mock.calls).toEqual([["/api/auth/login?returnTo=%2Fbudgets"]]);
    } finally {
      assign.mockRestore();
    }
  });

  it("signing in with SSO from the consent page's link comes back to it", () => {
    const assign = spyOn(window.location, "assign").mockImplementation(() => {});
    try {
      render({ enabled: true, localLogin: true }, new URLSearchParams({ returnTo: "/oauth/authorize?client_id=c&state=s" }));
      fireEvent.click(ssoButton()!);
      expect(assign.mock.calls).toEqual([["/api/auth/login?returnTo=%2Foauth%2Fauthorize%3Fclient_id%3Dc%26state%3Ds"]]);
    } finally {
      assign.mockRestore();
    }
  });

  it("once signed in, goes back to the consent page the link named, and otherwise to the budgets", () => {
    // Replaced, so Back from the consent page doesn't land on sign-in and bounce.
    const replaced = spyOn(window.location, "replace").mockImplementation(() => {});
    const followed = spyOn(window.location, "assign").mockImplementation(() => {});
    try {
      const user = { user_id: "u-1", username: "alice" };
      const back = buildRouter(PATH.LOGIN, new URLSearchParams({ returnTo: "/oauth/authorize?client_id=c" }));
      renderWithContext(<LoginPage />, buildContext({ user, router: back.router }));
      expect(replaced.mock.calls).toEqual([["/oauth/authorize?client_id=c"]]);
      expect(back.calls.go).toEqual([]);
      cleanup();

      // Any other page on this site is not followed: a link from another
      // site could otherwise reach it with the session cookie.
      const elsewhere = buildRouter(PATH.LOGIN, new URLSearchParams({ returnTo: "/api/new-chart" }));
      renderWithContext(<LoginPage />, buildContext({ user, router: elsewhere.router }));
      expect(replaced.mock.calls.length).toBe(1);
      expect(elsewhere.calls.go.map((call) => [call.path, call.reset])).toEqual([[PATH.BUDGETS, true]]);
      expect(followed.mock.calls).toEqual([]);
    } finally {
      replaced.mockRestore();
      followed.mockRestore();
    }
  });

  it("sent by the consent page to sign in with SSO, goes on to the provider at once, once", () => {
    // Replaced, so Back from the provider doesn't land on sign-in and bounce.
    const replaced = spyOn(window.location, "replace").mockImplementation(() => {});
    const followed = spyOn(window.location, "assign").mockImplementation(() => {});
    try {
      const params = new URLSearchParams({ returnTo: "/oauth/authorize?client_id=c", via: "sso" });
      const toProvider = ["/api/auth/login?returnTo=%2Foauth%2Fauthorize%3Fclient_id%3Dc"];
      // StrictMode runs effects twice, as the app does in development.
      const context = buildContext({ sso: { enabled: true, localLogin: true }, router: buildRouter(PATH.LOGIN, params).router });
      renderWithContext(<StrictMode><LoginPage /></StrictMode>, context);
      expect(replaced.mock.calls).toEqual([toProvider]);
      cleanup();

      // A browser already signed in signs in through single sign-on too,
      // rather than going straight back.
      const signedIn = buildRouter(PATH.LOGIN, params);
      const user = { user_id: "u-1", username: "alice" };
      renderWithContext(<LoginPage />, buildContext({ user, sso: { enabled: true, localLogin: true }, router: signedIn.router }));
      expect(replaced.mock.calls).toEqual([toProvider, toProvider]);
      expect(signedIn.calls.go).toEqual([]);
      cleanup();

      // Not without single sign-on on, nor without a consent page to go back to.
      render({ enabled: false, localLogin: true }, params);
      cleanup();
      render({ enabled: true, localLogin: true }, new URLSearchParams({ returnTo: "/budgets", via: "sso" }));
      expect(replaced.mock.calls.length).toBe(2);
      expect(followed.mock.calls).toEqual([]);
    } finally {
      replaced.mockRestore();
      followed.mockRestore();
    }
  });

  it("takes only the consent page as the way back", () => {
    for (const path of ["/oauth/authorize?client_id=c", "/oauth/authorize?"]) expect(consentReturnTo(path)).toBe(path);
    for (const path of [
      null,
      "",
      "/",
      "/budgets",
      "/api/new-chart",
      "/oauth/authorize",
      "/oauth/authorize/../api/new-chart?x",
      "oauth/authorize?x",
      "//evil.example/oauth/authorize?x",
      "/oauth/authorize?\\evil",
      "/oauth/authorize?\tx",
      "/oauth/authorize?a b",
      "https://evil.example/oauth/authorize?x",
      `/oauth/authorize?${"x".repeat(2048)}`,
    ]) {
      expect(consentReturnTo(path)).toBeNull();
    }
  });

  it.each([
    [
      "account_exists",
      "An account with your username already exists here and is not linked to your SSO account. Ask the administrator to link it.",
    ],
    ["no_access", "Your SSO account does not have access to this app."],
    ["unavailable", "The sign-in service is unavailable. Please try again later."],
    ["something-new", "SSO sign-in failed. Please try again."],
  ])("explains sso_error=%s", (code, message) => {
    render({ enabled: true, localLogin: false }, new URLSearchParams({ sso_error: code }));
    expect(document.querySelector(".LoginPage-error")?.textContent).toBe(message);
  });
});
