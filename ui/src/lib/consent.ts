// Asking for a consent (page 22) as one step of a longer flow. The dialog itself is
// `components/ConsentDialog`; these helpers wait for the answer.
import { commands, type ConsentPurpose, type ConsentRow, type ProviderStatus } from "@/bindings";
import { CONSENTS_KEY, PROVIDER_KEY, queryClient, unwrap } from "@/lib/app";
import { askConsent } from "@/lib/store";

/** The consent rows, or `undefined` when they can't be read (the service then answers itself). */
export async function readConsents(): Promise<ConsentRow[] | undefined> {
  try {
    return await queryClient.fetchQuery({ queryKey: CONSENTS_KEY, queryFn: () => unwrap(commands.getConsents()) });
  } catch {
    return undefined;
  }
}

export function isAllowed(rows: ConsentRow[], purpose: ConsentPurpose): boolean {
  return rows.find((r) => r.purpose === purpose)?.allowed ?? false;
}

/** The configured provider's id, as last read. */
export function currentProvider(): string | null {
  return queryClient.getQueryData<ProviderStatus>(PROVIDER_KEY)?.provider ?? null;
}

/**
 * Opens the consent dialog and waits for the answer. The dialog closes itself right after
 * `onDone`, so a second question must not be asked from inside that callback; after `await` it can.
 */
export function askFor(purpose: ConsentPurpose): Promise<boolean> {
  return new Promise((resolve) => askConsent({ purpose, onDone: resolve }));
}

/**
 * Asks for `survey`. "Don't allow" is told to the service before anything else runs: the service
 * can do without this consent, and would otherwise ask for it again by itself.
 */
export async function askForSurvey(): Promise<boolean> {
  if (await askFor("survey")) return true;
  const provider = currentProvider();
  if (provider) {
    try {
      queryClient.setQueryData(CONSENTS_KEY, await unwrap(commands.setConsent(provider, "survey", false)));
    } catch {
      // The service asks again at worst.
    }
  }
  return false;
}

/** [Allow a full look]: asks for `survey` unless it is allowed already. */
export async function allowFullLook(): Promise<boolean> {
  const rows = await readConsents();
  return (rows !== undefined && isAllowed(rows, "survey")) || askForSurvey();
}
