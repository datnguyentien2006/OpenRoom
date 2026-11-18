// Sign in / create account.
//
// One form, two submit paths (the button chooses which endpoint). Validation
// runs before the request so an invalid id never becomes a round trip, and the
// server's own error is shown verbatim when it refuses.

import { $, setError } from "../dom";
import { api, type Me } from "../api";
import { t } from "../i18n";

const USER_PATTERN = /^[a-z0-9._-]+$/;

type AuthDeps = { onAuthenticated: (me: Me) => void };

export function initAuth(deps: AuthDeps): void {
  const form = $("auth-form");
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    void submit("login", deps);
  });
  $("b-register").addEventListener("click", () => void submit("register", deps));
}

function validate(user: string, pass: string): string | null {
  if (!user || !pass) return t("err.required");
  if (user.length < 3) return t("err.userIdMin");
  if (!USER_PATTERN.test(user)) return t("err.userIdPattern");
  if (pass.length < 8) return t("err.passwordMin");
  return null;
}

async function submit(kind: "login" | "register", deps: AuthDeps): Promise<void> {
  setError("auth-error", null);
  const user = $<HTMLInputElement>("f-user").value.trim();
  const pass = $<HTMLInputElement>("f-pass").value;

  const problem = validate(user, pass);
  if (problem) {
    setError("auth-error", problem);
    return;
  }

  try {
    const me = await api<Me>(`/api/${kind}`, {
      user_id: user,
      password: pass,
      // The account's display name is the user id unless the welcome screen is
      // given a better one; the form no longer asks twice.
      display_name: "",
    });
    deps.onAuthenticated(me);
  } catch (error) {
    setError("auth-error", (error as Error).message);
  }
}
