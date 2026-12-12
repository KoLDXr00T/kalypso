import { useState } from "react";
import { Button } from "@astryxdesign/core/Button";
import { TextInput } from "@astryxdesign/core/TextInput";
import { siGithub, siGitlab, siGoogle, type SimpleIcon } from "simple-icons";
import { useStore } from "../store";
import { Logo } from "../components/Logo";
import type { AuthProvider } from "../types";

const PROVIDERS: { id: Exclude<AuthProvider, "email">; label: string; icon: SimpleIcon }[] = [
  { id: "google", label: "Google", icon: siGoogle },
  { id: "github", label: "GitHub", icon: siGithub },
  { id: "gitlab", label: "GitLab", icon: siGitlab },
];

export function BrandIcon({ icon, size = 16 }: { icon: SimpleIcon; size?: number }) {
  return (
    <svg viewBox="0 0 24 24" width={size} height={size} fill="currentColor" role="img" aria-label={icon.title} style={{ flex: "none" }}>
      <path d={icon.path} />
    </svg>
  );
}

export const providerIcon = (id: AuthProvider) => PROVIDERS.find((p) => p.id === id)?.icon;
export const providerLabel = (id: AuthProvider) => PROVIDERS.find((p) => p.id === id)?.label ?? "Email";

// Local sign-in. Provider sign-in (OAuth with PKCE on a loopback redirect,
// ARCHITECTURE.md §4.16) arrives with accounts in #37; until then the
// provider buttons are shown but disabled.
export function Auth() {
  const { dispatch } = useStore();
  const [mode, setMode] = useState<"signin" | "signup">("signin");
  const [name, setName] = useState("");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState("");
  const submit = (e: React.FormEvent) => {
    e.preventDefault();
    if (mode === "signup" && !name.trim()) return setError("Enter your name.");
    if (!/^[^@\s]+@[^@\s]+\.[^@\s]+$/.test(email)) return setError("Enter a valid email address.");
    if (password.length < 8) return setError("Password must be at least 8 characters.");
    dispatch({
      type: "login",
      session: { name: name.trim() || email.split("@")[0], email, provider: "email", linked: ["email"], since: new Date().toISOString().slice(0, 10) },
    });
  };

  const switchMode = () => {
    setMode(mode === "signin" ? "signup" : "signin");
    setError("");
  };

  return (
    <div className="auth">
      <div className="auth-card">
        <div style={{ marginBottom: 6 }}><Logo size={64} /></div>
        <div>
          <h1>{mode === "signin" ? "Sign in to KALYPSO" : "Create your KALYPSO account"}</h1>
          <p className="dim" style={{ margin: "4px 0 0" }}>{mode === "signin" ? "Welcome back." : "One account for every namespace and machine."}</p>
        </div>

        {PROVIDERS.map((p) => (
          <Button key={p.id} label={`Continue with ${p.label}`} icon={<BrandIcon icon={p.icon} />} width="100%" isDisabled tooltip="Coming soon: sign-in with accounts (#37)" />
        ))}
        <p className="dim small" style={{ margin: 0, textAlign: "center" }}>Google, GitHub and GitLab sign-in are coming soon.</p>

        <div className="divider">or</div>

        <form onSubmit={submit} style={{ display: "flex", flexDirection: "column", gap: 12 }} noValidate>
          {mode === "signup" && <TextInput label="Name" value={name} onChange={setName} autoComplete="name" width="100%" />}
          <TextInput label="Email" type="email" value={email} onChange={setEmail} autoComplete="email" width="100%" />
          <TextInput label="Password" type="password" value={password} onChange={setPassword} autoComplete={mode === "signin" ? "current-password" : "new-password"} width="100%" />
          {error && <div className="field-error" role="alert">{error}</div>}
          <Button type="submit" variant="primary" label={mode === "signin" ? "Sign in" : "Create account"} width="100%" />
        </form>

        <div className="dim small" style={{ textAlign: "center" }}>
          {mode === "signin" ? "New to KALYPSO? " : "Already have an account? "}
          <button type="button" className="link" onClick={switchMode}>{mode === "signin" ? "Create an account" : "Sign in"}</button>
        </div>
      </div>
    </div>
  );
}
