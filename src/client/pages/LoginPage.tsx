import { useEffect, useState, FormEvent } from "react";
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

/**
 * Where a link asked to go once signed in, such as the AI agent connector's
 * consent page; `null` unless it is a path on this site. Held to the server's
 * test for single sign-on's way back: browsers drop tabs and newlines and
 * read a backslash as a slash, so any of those, a space or a control
 * character is refused, and the path must still resolve to this origin.
 */
export const localReturnTo = (raw: string | null): string | null => {
  if (raw === null || raw.length > 2048 || !raw.startsWith("/") || raw.startsWith("//")) return null;
  if ([...raw].some((c) => c <= " " || c === "\u007f" || c === "\\")) return null;
  try {
    return new URL(raw, window.location.origin).origin === window.location.origin ? raw : null;
  } catch {
    return null;
  }
};

const signInWithSso = (returnTo: string) => {
  window.location.assign(`/api/auth/login?returnTo=${encodeURIComponent(returnTo)}`);
};

export const LoginPage = () => {
  const { user, setUser, router, sso } = useAppContext();
  const { path, go } = router;
  const returnTo = localReturnTo(router.getActiveParams(PATH.LOGIN).get(RETURN_TO_PARAM));

  useEffect(() => {
    if (!user || path !== PATH.LOGIN) return;
    // Back to the page that sent here, which is not the app's own.
    if (returnTo) window.location.assign(returnTo);
    else go(PATH.BUDGETS, { reset: true });
  }, [user, path, go, returnTo]);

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
          <button type="button" onClick={() => signInWithSso(returnTo ?? `/${PATH.BUDGETS}`)}>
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
