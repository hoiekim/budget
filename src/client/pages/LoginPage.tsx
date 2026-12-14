import { useEffect, useRef, useState, FormEvent } from "react";
import { LoginPostResponse } from "client/common";
import { SSO_ERROR_PARAM, SsoError } from "client/common";
import { useAppContext, call, PATH } from "client";

const SSO_ERROR_MESSAGES: Record<SsoError, string> = {
  [SsoError.AccountExists]:
    "An account with your username already exists here and is not linked to your SSO account. Ask the administrator to link it.",
  [SsoError.NoAccess]: "Your SSO account does not have access to this app.",
  [SsoError.Expired]: "The sign-in took too long or was started elsewhere. Please try again.",
  [SsoError.Unavailable]: "The sign-in service is unavailable. Please try again later.",
  [SsoError.Failed]: "SSO sign-in failed. Please try again.",
};

const isSsoError = (code: string): code is SsoError =>
  (Object.values(SsoError) as string[]).includes(code);

const ssoErrorMessage = (code: string | null): string => {
  if (code === null) return "";
  return SSO_ERROR_MESSAGES[isSsoError(code) ? code : SsoError.Failed];
};

/** The query parameter that names where to go once signed in. */
const RETURN_TO_PARAM = "returnTo";
/** The query parameter, and its value, that asks to sign in through single sign-on at once. */
const VIA_PARAM = "via";
const VIA_SSO = "sso";

/** The AI agent connector's consent page, the one page sign-in goes back to. */
const CONSENT_PAGE = "/oauth/authorize?";

/**
 * Where a link asked to go once signed in: the AI agent connector's consent
 * page, which sends the browser here to sign in; `null` for anything else.
 * Following any path on this site would make a navigation from this site,
 * which carries the session cookie that another site's link cannot. Held to
 * the server's test for single sign-on's way back too: browsers drop tabs and
 * newlines and read a backslash as a slash, so any of those, a space or a
 * control character is refused, and the path must still resolve to this origin.
 */
export const consentReturnTo = (raw: string | null): string | null => {
  if (raw === null || raw.length > 2048 || !raw.startsWith(CONSENT_PAGE)) return null;
  if ([...raw].some((c) => c <= " " || c === "\u007f" || c === "\\")) return null;
  try {
    const url = new URL(raw, window.location.origin);
    return url.origin === window.location.origin && url.pathname === "/oauth/authorize" ? raw : null;
  } catch {
    return null;
  }
};

/** Single sign-on's start, coming back to `returnTo`. */
const ssoSignIn = (returnTo: string) => `/api/auth/login?returnTo=${encodeURIComponent(returnTo)}`;

export const LoginPage = () => {
  const { user, setUser, router, sso } = useAppContext();
  const { path, go } = router;
  const loginParams = router.getActiveParams(PATH.LOGIN);
  const returnTo = consentReturnTo(loginParams.get(RETURN_TO_PARAM));
  const ssoAtOnce = sso.enabled && returnTo !== null && loginParams.get(VIA_PARAM) === VIA_SSO;

  useEffect(() => {
    // Asked to sign in through single sign-on, a signed-in browser signs in too.
    if (!user || path !== PATH.LOGIN || ssoAtOnce) return;
    // Back to the consent page that sent here, which is not the app's own.
    // Replaced, not followed, so Back from there doesn't land here and bounce.
    if (returnTo) window.location.replace(returnTo);
    else go(PATH.BUDGETS, { reset: true });
  }, [user, path, go, returnTo, ssoAtOnce]);

  // The consent page's Sign in with SSO, or single sign-on as the only way
  // in: on to the provider at once, signed in here or not, and once. This
  // page is replaced, so Back from the provider doesn't land here and bounce.
  const leftForSso = useRef(false);
  useEffect(() => {
    if (path !== PATH.LOGIN || !ssoAtOnce || !returnTo || leftForSso.current) return;
    leftForSso.current = true;
    window.location.replace(ssoSignIn(returnTo));
  }, [path, ssoAtOnce, returnTo]);

  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [errorMessage, setErrorMessage] = useState("");
  const [isLoading, setIsLoading] = useState(false);

  const shownError =
    errorMessage || ssoErrorMessage(router.getActiveParams(PATH.LOGIN).get(SSO_ERROR_PARAM));
  const errorRow = shownError && <div className="LoginPage-error">{shownError}</div>;

  const onSubmit = (e: FormEvent) => {
    e.preventDefault();
    setErrorMessage("");
    setIsLoading(true);
    call.post<LoginPostResponse>("/api/login", { username, password }).then((r) => {
      setIsLoading(false);
      if (r.status === "success") {
        setUser(r.body);
        setUsername("");
        setPassword("");
      } else {
        setErrorMessage(r.message || "Login failed. Please try again.");
      }
    }).catch(() => {
      setIsLoading(false);
      setErrorMessage("Network error. Please try again.");
    });
  };

  return (
    <div className="LoginPage">
      {sso.enabled && (
        <div>
          <button type="button" onClick={() => window.location.assign(ssoSignIn(returnTo ?? `/${PATH.BUDGETS}`))}>
            Sign in with SSO
          </button>
        </div>
      )}
      {sso.localLogin ? (
        <form onSubmit={onSubmit}>
          <div>
            <input
              name="username"
              autoComplete="username"
              value={username}
              onChange={(e) => {
                setUsername(e.target.value);
                setErrorMessage("");
              }}
            />
          </div>
          <div>
            <input
              name="password"
              type="password"
              autoComplete="current-password"
              value={password}
              onChange={(e) => {
                setPassword(e.target.value);
                setErrorMessage("");
              }}
            />
          </div>
          {errorRow}
          <div>
            <button type="submit" disabled={isLoading}>
              {isLoading ? "Logging in..." : "Login"}
            </button>
          </div>
        </form>
      ) : (
        errorRow
      )}
    </div>
  );
};
