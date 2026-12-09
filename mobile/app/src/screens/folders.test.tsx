import { beforeEach, expect, jest, test } from "@jest/globals";
import { fireEvent, render, screen } from "@testing-library/react-native";
import type { HostSummary } from "../../../../src/remote/hostSummary.ts";
import {
  type FolderListing,
  KriyonNative,
} from "../../modules/kriyon-native/index.ts";
import { childPath, folderName, usePhone } from "../state/phone.ts";
import { NewSessionSheet } from "./NewSessionScreen.tsx";

jest.mock("../../modules/kriyon-native/index.ts", () => ({
  KriyonNative: {
    addProject: jest.fn(),
    listFolders: jest.fn(),
    startSession: jest.fn(),
  },
}));

const native = jest.mocked(KriyonNative);
const MAC = "ab".repeat(32);

const host: HostSummary = {
  hostId: MAC,
  hostName: "Mac",
  link: "connected",
  mayStart: true,
  projects: [{ id: "p1", name: "app", parked: false }],
  refused: null,
  role: "controller",
  sessions: [],
};

const listing = (path: string, names: string[], more = false): string =>
  JSON.stringify({
    folders: names.map((name) => ({
      isGit: name === "api",
      isProject: name === "app",
      name,
    })),
    more,
    path,
  } satisfies FolderListing);

/** Home has three folders; `api` has one; the rest are empty. */
function aComputer(): void {
  native.listFolders.mockImplementation((_host, path) => {
    if (path === null || path === "/Users/me") {
      return Promise.resolve(listing("/Users/me", ["api", "app", "notes"]));
    }
    if (path === "/Users/me/api") {
      return Promise.resolve(listing(path, ["docs"]));
    }
    return Promise.resolve(listing(path, []));
  });
}

beforeEach(() => {
  jest.clearAllMocks();
  usePhone.setState(usePhone.getInitialState());
  usePhone.setState({
    screen: { hostId: MAC, kind: "new" },
    states: { [MAC]: host },
  });
});

test("a folder's name is the last part of its path, in either separator", () => {
  expect(folderName("/Users/me/app")).toBe("app");
  expect(folderName("/Users/me/app/")).toBe("app");
  expect(folderName("C:\\Users\\me")).toBe("me");
  expect(folderName("/")).toBe("/");
});

test("a folder's child path keeps the computer's own separator", () => {
  expect(childPath("/Users/me", "app")).toBe("/Users/me/app");
  expect(childPath("/", "app")).toBe("/app");
  expect(childPath("C:\\Users\\me", "app")).toBe("C:\\Users\\me\\app");
});

test("the picker lists home, goes into a folder and back up", async () => {
  aComputer();
  await render(<NewSessionSheet hostId={MAC} />);
  await fireEvent.press(
    screen.getByRole("button", { name: "Open a folder on Mac" })
  );
  expect(native.listFolders).toHaveBeenCalledWith(MAC, null);
  expect(
    await screen.findByRole("button", { name: "api, git repository" })
  ).toBeOnTheScreen();
  expect(
    screen.getByRole("button", { name: "app, a project already" })
  ).toBeOnTheScreen();
  await fireEvent.press(
    screen.getByRole("button", { name: "api, git repository" })
  );
  expect(native.listFolders).toHaveBeenLastCalledWith(MAC, "/Users/me/api");
  expect(await screen.findByRole("button", { name: "docs" })).toBeOnTheScreen();
  await fireEvent.press(screen.getByRole("button", { name: "Up one folder" }));
  expect(
    await screen.findByRole("button", { name: "notes" })
  ).toBeOnTheScreen();
  // Back at home: there is no folder above, so it goes back to the projects.
  expect(screen.queryByRole("button", { name: "Up one folder" })).toBeNull();
  await fireEvent.press(
    screen.getByRole("button", { name: "Back to projects" })
  );
  expect(
    await screen.findByRole("radio", { name: "app, No open sessions" })
  ).toBeOnTheScreen();
});

test("using a folder adds it and starts there", async () => {
  aComputer();
  native.addProject.mockResolvedValue("/Users/me/notes");
  native.startSession.mockResolvedValue("s9");
  await render(<NewSessionSheet hostId={MAC} />);
  await fireEvent.press(
    screen.getByRole("button", { name: "Open a folder on Mac" })
  );
  await fireEvent.press(await screen.findByRole("button", { name: "notes" }));
  await screen.findByText("/Users/me/notes");
  await fireEvent.press(screen.getByRole("button", { name: "Use “notes”" }));
  expect(native.addProject).toHaveBeenCalledWith(MAC, "/Users/me/notes", null);
  await fireEvent.press(
    await screen.findByRole("button", { name: "Start session" })
  );
  expect(native.startSession).toHaveBeenCalledWith(
    MAC,
    "/Users/me/notes",
    null
  );
});

test("a new folder is made inside the one shown", async () => {
  aComputer();
  native.addProject.mockResolvedValue("/Users/me/fresh");
  await render(<NewSessionSheet hostId={MAC} />);
  await fireEvent.press(
    screen.getByRole("button", { name: "Open a folder on Mac" })
  );
  await screen.findByRole("button", { name: "notes" });
  await fireEvent.changeText(screen.getByLabelText("New folder name"), "fresh");
  await fireEvent.press(
    screen.getByRole("button", { name: "Make folder and use it" })
  );
  expect(native.addProject).toHaveBeenCalledWith(MAC, "/Users/me", "fresh");
  expect(usePhone.getState().newSessionProject).toBe("/Users/me/fresh");
});

test("a computer too old to browse hides the picker", async () => {
  native.listFolders.mockRejectedValue(
    Object.assign(new Error("too old"), { code: "Unsupported" })
  );
  await render(<NewSessionSheet hostId={MAC} />);
  await fireEvent.press(
    screen.getByRole("button", { name: "Open a folder on Mac" })
  );
  expect(
    await screen.findByRole("radio", { name: "app, No open sessions" })
  ).toBeOnTheScreen();
  expect(
    screen.queryByRole("button", { name: "Open a folder on Mac" })
  ).toBeNull();
});

test("a refused folder says why and stays", async () => {
  aComputer();
  await render(<NewSessionSheet hostId={MAC} />);
  await fireEvent.press(
    screen.getByRole("button", { name: "Open a folder on Mac" })
  );
  native.listFolders.mockRejectedValue(
    Object.assign(new Error("That folder isn't one Kriyon may use."), {
      code: "Refused",
    })
  );
  await fireEvent.press(await screen.findByRole("button", { name: "notes" }));
  expect(
    await screen.findByText("That folder isn't one Kriyon may use.")
  ).toBeOnTheScreen();
  expect(screen.getByText("/Users/me")).toBeOnTheScreen();
});

test("Back goes up a folder while the picker shows", async () => {
  aComputer();
  await usePhone.getState().browseFolders(MAC);
  await usePhone.getState().openFolder("api");
  expect(usePhone.getState().back()).toBe(true);
  await Promise.resolve();
  expect(usePhone.getState().screen).toEqual({ hostId: MAC, kind: "new" });
  expect(usePhone.getState().folders?.trail).toEqual(["/Users/me"]);
});
