import { notFound } from "next/navigation";

/**
 * A page that always fails on the server, so the CSP gate can check the
 * policy on Next's 500 page (ADR-0010 §7). Exists only in the mock build;
 * a normal build answers 404.
 */
export default function ServerErrorProbe(): never {
  if (process.env.METRILARK_MOCK_API !== "1") {
    notFound();
  }
  throw new Error("Intentional server error for the CSP gate");
}
