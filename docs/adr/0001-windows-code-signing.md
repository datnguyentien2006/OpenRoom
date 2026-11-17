# ADR-0001 — Windows code signing

**Status:** proposed (2026-11-17)
**Decision owner:** operator
**Note:** constraints from the operator that this ADR respects: Smart App Control
is not to be touched on the development laptop, and disabling it is not an option
to be proposed.

## Context

Two separate Windows mechanisms decide whether our desktop app runs:

1. **Smart App Control (SAC)** — machine-local, Windows 11. In *enforce* mode it
   blocks unsigned/low-reputation executables at launch. Measured on this laptop:
   even our own freshly compiled **build scripts** and **proc-macro DLLs** were
   blocked (`os error 4551`, Code Integrity event 3077, policy
   `{0283AC0F-FFF1-49AE-ADA1-8A933130CAD6}`, `VerifiedAndReputablePolicyState = 1`).
2. **SmartScreen** — reputation-based warning on downloaded files, affects
   customers regardless of SAC.

Those are not the same gate. Signing is necessary for a credible Windows product
and may or may not be *sufficient* for SAC; see "What signing does not buy".

## Options (prices verified 2026-11-17, not from memory)

| Option | Cost | Key storage | Eligibility | Notes |
|---|---|---|---|---|
| **Azure Artifact Signing** (renamed from *Trusted Signing*; formerly Azure Code Signing) | **$9.99/mo Basic** — 5,000 signatures/mo, then $0.005 each; **$99.99/mo Premium** — 100,000/mo | Microsoft-managed HSM, no token to buy or lose | Organizations in **US, Canada, EU, UK**; **individuals in US and Canada only** | Short-lived certificates issued per signing job; CI-friendly; no USB token in the build machine |
| **OV code signing certificate** | roughly **$300–670/year** (Sectigo ~$536/yr on a 5-year term; other CAs higher) | FIPS 140-2 token or CA cloud HSM | Company identity validation (D-U-N-S/registration, callback) | Standard for general software; EV not required for user-mode apps |
| **EV code signing certificate** | materially more than OV (typically 1.5–3×) | FIPS 140-2 Level 2 token/HSM **mandatory** | Extended validation | **No longer bypasses SmartScreen by default** (Microsoft changed this); EV is only *required* for kernel-mode drivers |
| **Do nothing / ship unsigned** | $0 | — | — | Blocked outright wherever SAC is in enforce mode; heavy SmartScreen friction elsewhere |

Sources: Microsoft's code-signing options and SmartScreen-reputation docs;
Azure Artifact Signing pricing page (Basic $9.99 / Premium $99.99, $0.005 per
signature over quota); CA reseller pricing for OV/EV, which varies by term and
validation speed.

## Decision

**Proposed:** use **Azure Artifact Signing (Basic)** for all Windows artifacts if
the operator qualifies (individual in US/Canada, or a registered organisation in
US/Canada/EU/UK). It is ~1–2 % of the cost of an OV certificate per year, needs
no hardware token, and integrates with CI without a build-server HSM.

If ineligible, buy an **OV** certificate — not EV. EV buys nothing for a
user-mode app any more and costs more in both money and token logistics.

**Do not purchase anything until there is an artifact worth distributing.** Phase
1–2 ship a browser client (see ADR-0002), which needs no signature at all.

## What signing does *not* buy

- **It does not guarantee SAC will allow the app.** SAC consults Microsoft's
  reputation service; a freshly issued certificate from a new publisher is not
  automatically reputable. Microsoft's own guidance says reputation builds over
  time, and the historical "EV = instant reputation" behaviour is gone.
- Therefore the SAC question can only be settled **empirically on a SAC machine**,
  with a signed build, by watching whether it launches. That test is not possible
  on the development laptop for the reason in the context section: our unsigned
  binaries are blocked before they run, and a signed build would need the
  certificate the operator has not bought.
- SmartScreen warnings for a new publisher are expected and normal; they decay
  with download volume.

## Consequences

- **Phase 5's gate needs a measurement venue** (a Windows machine without SAC, or
  with SAC off by the owner's own decision). Until then, installer size and
  dependency/licence footprint are measurable; launch/RAM/startup are not.
- Signing becomes a release-engineering task with a monthly cost, not a one-off:
  budget it per release train, and keep the signing identity (not the key) in the
  release checklist.
- If the product ever ships a kernel driver (it should not — the desktop app is a
  WebView shell), EV becomes mandatory and this ADR must be revisited.

## Open questions for the operator

1. Do you qualify for Azure Artifact Signing (individual residency in US/Canada,
   or an organisation registered in US/CA/EU/UK)?
2. Is a Windows machine **without** SAC going to exist for Phase 5 measurement,
   or does Phase 5 stay "cross-compile + installer size only" indefinitely?