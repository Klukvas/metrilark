import { afterEach, describe, expect, it, vi } from "vitest";

import { listen, type SessionNotice } from "@/lib/session/broadcast";
import { parseOrganizationId } from "@/lib/url/ids";

/** The listening end of the channel: the test plays the other tab's message. */
class FakeChannel {
  static last: FakeChannel | null = null;
  onmessage: ((event: MessageEvent<unknown>) => void) | null = null;
  constructor() {
    FakeChannel.last = this;
  }
  postMessage(): void {}
  close(): void {}
}

function hear(data: unknown): SessionNotice[] {
  vi.stubGlobal("BroadcastChannel", FakeChannel);
  const heard: SessionNotice[] = [];
  const stop = listen((notice) => heard.push(notice));
  FakeChannel.last?.onmessage?.(new MessageEvent("message", { data }));
  stop();
  return heard;
}

describe("cross-tab session notices", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  const id = "org_01j3tw4000e00800000000005h";

  it("the ids used in the access-loss tests are valid organization ids", () => {
    expect(parseOrganizationId(id)).not.toBeNull();
    expect(parseOrganizationId("org_01j3tw4000e00800000000006h")).not.toBeNull();
  });

  it("passes a lost organization's id through with the change of access", () => {
    expect(hear({ type: "access_changed", lostOrganizationId: id })).toEqual([{ type: "access_changed", lostOrganizationId: id }]);
  });

  it("drops an id that is not an organization id and keeps a plain change of access", () => {
    expect(hear({ type: "access_changed", lostOrganizationId: "../../evil" })).toEqual([{ type: "access_changed" }]);
    expect(hear({ type: "access_changed", lostOrganizationId: 42 })).toEqual([{ type: "access_changed" }]);
  });

  it("ignores unknown payloads and keeps logout as it is", () => {
    expect(hear({ type: "navigate", to: "/x" })).toEqual([]);
    expect(hear("logout")).toEqual([]);
    expect(hear({ type: "logout", lostOrganizationId: id })).toEqual([{ type: "logout" }]);
  });
});
