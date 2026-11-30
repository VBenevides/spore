# Frontend Architecture and Quality Review Reference

Judge framework-native patterns first. Frontend architecture includes **module organization**, **UI composition**, **state ownership**, **data fetching**, and **rendering strategy**; these are orthogonal dimensions, not one multiple-choice label.

## Architecture catalog

| Pattern / style | Typical signals | Fit / trade-off | What to verify |
| --- | --- | --- | --- |
| Component-based | Components compose UI from smaller units | Most React/Vue/Svelte/Angular apps | Clear responsibilities, stable interfaces, appropriate component size, no excessive prop drilling |
| Feature-first / vertical slice | `features/<feature>` owns UI/hooks/API/state/tests | Medium/large apps with many features | Public imports/boundaries, avoid circular feature dependencies, co-location vs duplication |
| Layered / by type | `components/`, `services/`, `hooks/`, `pages/` | Small and framework-native projects | Discoverability, cohesion, shared folder growth, dependency discipline |
| Feature-Sliced Design (FSD) | app/pages/widgets/features/entities/shared layers | Apps with explicit dependency/ownership conventions | Layers import only permitted lower layers, public APIs, avoiding over-segmentation |
| Atomic Design | atoms/molecules/organisms/templates/pages | Design systems and reusable UI inventories | Consistent composition; feature behavior isn't fragmented across arbitrary atomic categories |
| MVC / MVP / MVVM | Controller/presenter/view-model separates view and logic | Frameworks with dedicated view models or presenters | Testable presentation logic, no business rules buried in UI |
| Flux / Redux / unidirectional data flow | Actions -> reducers/store -> views | Complex shared client-side state | Ownership, immutable updates, selectors, avoid using global store for everything |
| Local + server-state split | Local component state vs query cache/server data | Most data-driven apps | Caching/invalidation, avoid copying all server state into global client store |
| SSR / SSG / CSR / hybrid | Routes render on server/build/client | SEO, personalization, interactivity needs vary | Correct server/client boundaries, hydration consistency, data-fetching placement, caching, sensitive data exposure |
| Microfrontends | Independently built/deployed feature apps | Multiple independent teams/release cycles | Shared dependencies, design consistency, cross-app state, routing, cost/latency |
| BFF (backend-for-frontend) | FE-facing aggregation/API layer | Multi-backend coordination or client-specific shaping | BFF hides secrets, avoids excessive network hops, coherent auth & error semantics |

Do not classify Redux as a full application architecture or Atomic Design as a rendering strategy. Do not recommend state libraries, microfrontends, SSR, or FSD merely because they are popular.

## Frontend assessment checklist

### A. Composition and modularity
- [ ] View/component responsibilities clear; business logic moved only where it improves cohesion/testability.
- [ ] Feature ownership clear, no pervasive cross-feature internal imports or cyclic dependencies.
- [ ] Shared utilities/components genuinely reusable; avoid sprawling `shared/` or `utils/` repositories.
- [ ] Routing/layout boundaries logical, errors contained, and data/API integration not duplicated across screens.
- [ ] Framework idioms followed; conventions documented; avoid unnecessary custom frameworks.

### B. State and data flow
- [ ] Local UI state, URL state, form state, server state, and app-wide state stored in appropriate places.
- [ ] No unnecessary duplicated or derived state, stale copies, prop-driven synchronization bugs, or hidden mutable global state.
- [ ] Clear async states: loading, empty, success, error, retries, optimistic update rollback, cancellation and race conditions.
- [ ] API contracts, cache keys, invalidation, optimistic updates, pagination and error handling coherent.
- [ ] Avoid sequential fetch waterfalls where requests can be parallel; don't parallelize dependent requests.
- [ ] For SSR/hybrid apps, server/client component boundaries, hydration, serialization, cache scope, and credential handling correct.

### C. Rendering, interaction and web performance
- [ ] Identify costly re-renders from measured traces or clear data-flow fanout; don't prescribe blanket `memo`/`useMemo`/`useCallback`.
- [ ] Long lists/tables may need virtualization only if datasets and interaction patterns justify it.
- [ ] Bundle/chunk analysis: heavy dependencies, tree-shaking, route-level splitting, unused polyfills, unnecessary client JS.
- [ ] Image sizing/compression/formats, responsive loading, lazy-load below fold; preserve priority of the LCP resource.
- [ ] Font loading, CSS size, render-blocking requests, main-thread tasks, animation/layout work, DOM size, event listeners.
- [ ] Consider Core Web Vitals: LCP, INP, CLS; require RUM, lab tools, or explicitly label predictions as hypotheses.
- [ ] Avoid over-fetching or transmitting large JSON objects; detect backend latency vs frontend bottleneck.
- [ ] For real-time/long-running sessions, listeners/subscriptions/timers cleaned up; no memory leaks across navigation.

### D. Accessibility, usability and resilience
- [ ] Keyboard operability, focus management, sensible tab order, visible focus, semantic HTML, screen reader labels.
- [ ] Color contrast and non-color status cues; form validation messages, error annunciation, reduced motion where relevant.
- [ ] Responsive layout and touch targets across supported devices; internationalization and localization if required.
- [ ] Meaningful loading/empty/error states, offline/network failure behavior where applicable.
- [ ] Forms prevent double-submits and handle pending state; link/button semantics respected.

### E. Security and privacy
- [ ] XSS exposure: untrusted HTML/URLs, unsafe dynamic content rendering, HTML sanitization when necessary.
- [ ] Client does not expose server secrets or rely on client-side-only authorization.
- [ ] Cookies, CSRF and CORS expectations aligned with backend; minimize persistent token storage risk.
- [ ] Third-party scripts/dependencies, CSP, iframe/postMessage origin checks, open redirects, sensitive information in logs/URLs.
- [ ] Uploads/file previews guarded at the appropriate trust boundary; frontend checks complement backend validation.

### F. Quality, tests and delivery
- [ ] Type contracts, runtime validation where needed, typed API boundary and consistent error handling.
- [ ] Unit/component tests for pure behavior; integration/E2E for key user flows, accessibility and regressions.
- [ ] Test reliability, mocks reflecting real contracts, meaningful CI checks (lint/typecheck/build).
- [ ] Environment variables public vs secret separated; deploy artifacts, caching, source maps and observability safe.

## How to verify possible issues

1. Trace a core page: route -> data loading -> state ownership -> components -> API integration -> error/loading views.
2. Trace a representative mutation (form/action) and inspect validation, duplicate-submission safety, cache invalidation, and failure rollback.
3. Trace imports between features and shared modules; identify *consequential* coupling.
4. For rendering claims, use a profiler trace or explain the expected source of unnecessary work and how to measure it.
5. For Web Vitals, cite available RUM/Lighthouse/performance traces; otherwise mark `Needs measurement`.
6. For accessibility claims, cite exact markup/interactions; automated audit tools alone do not cover all a11y behavior.

## Review pitfalls to avoid

- Treating every re-render as a performance defect; React renders are normal.
- Recommending a global state library for a small app with minimal shared client state.
- Assuming SSR is universally faster; trade SEO, server cost, caching, hydration, user interactivity.
- Calling all large components bad without considering cohesion and maintenance cost.
- Optimizing bundle size without identifying affected routes, runtime metrics, or meaningful user impact.
- Confusing frontend route guards with server authorization.
