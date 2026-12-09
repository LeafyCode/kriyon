/**
 * The folder picker inside New session ([Folder browsing], ADR-0068): the
 * computer's home folder and the folders under it, one level at a time.
 * Tap a folder to go in; Up goes back. "Use “name”" saves the one shown
 * as a project, or a name makes one new folder inside it first; New
 * session then shows with it chosen. The computer checks every path.
 */
import { useState } from "react";
import {
  ActivityIndicator,
  Pressable,
  Text,
  TextInput,
  View,
} from "react-native";
import { Button, Icon, IconButton, useLook } from "../kit.tsx";
import { folderName, usePhone } from "../state/phone.ts";
import { fonts } from "../theme.ts";

export function FolderPicker() {
  const { t, text } = useLook();
  const folders = usePhone((state) => state.folders);
  const [name, setName] = useState("");
  const { addFolderProject, folderUp, openFolder } = usePhone.getState();
  if (!folders) {
    return null;
  }
  const { adding, error, listing, loading, trail } = folders;
  const busy = loading || adding;
  // The browse root has nothing above it: back goes to the projects.
  const atTop = trail.length <= 1;
  return (
    <View style={{ gap: 12 }}>
      <View style={{ alignItems: "center", flexDirection: "row", gap: 8 }}>
        <IconButton
          icon="back"
          label={atTop ? "Back to projects" : "Up one folder"}
          onPress={() => {
            folderUp().catch(() => undefined);
          }}
        />
        <Text
          numberOfLines={2}
          style={[text.small, { color: t.ink1, flex: 1 }]}
        >
          {listing?.path ?? ""}
        </Text>
        {loading ? (
          <ActivityIndicator accessibilityLabel="Loading" color={t.ink2} />
        ) : null}
      </View>
      {error ? (
        <Text style={[text.body, { color: t.red }]}>{error}</Text>
      ) : null}
      {/* Above the list, so a long one isn't scrolled past to use it. */}
      <Button
        disabled={!listing || busy}
        label={
          adding
            ? "Adding…"
            : `Use “${listing ? folderName(listing.path) : "this folder"}”`
        }
        onPress={() => {
          addFolderProject(null).catch(() => undefined);
        }}
        wide
      />
      <View style={{ gap: 6 }}>
        {listing?.folders.map((folder) => {
          let note: string | null = null;
          if (folder.isProject) {
            note = "a project already";
          } else if (folder.isGit) {
            note = "git repository";
          }
          return (
            <Pressable
              accessibilityLabel={
                note ? `${folder.name}, ${note}` : folder.name
              }
              accessibilityRole="button"
              disabled={busy}
              key={folder.name}
              onPress={() => {
                openFolder(folder.name).catch(() => undefined);
              }}
              style={({ pressed }) => ({
                alignItems: "center",
                backgroundColor: t.card,
                borderColor: t.line,
                borderRadius: 12,
                borderWidth: 1,
                flexDirection: "row",
                gap: 12,
                minHeight: 48,
                opacity: pressed ? 0.7 : 1,
                paddingHorizontal: 14,
              })}
            >
              <View style={{ flex: 1 }}>
                <Text style={[text.body, { color: t.ink }]}>{folder.name}</Text>
                {note ? <Text style={text.small}>{note}</Text> : null}
              </View>
              <Icon color={t.ink2} name="arrowRight" size={16} />
            </Pressable>
          );
        })}
        {listing && listing.folders.length === 0 ? (
          <Text style={text.bodyMuted}>No folders in here.</Text>
        ) : null}
        {listing?.more ? (
          <Text style={[text.caption, { color: t.ink2 }]}>
            Only the first 500 folders show.
          </Text>
        ) : null}
      </View>
      <View style={{ gap: 6 }}>
        <Text style={text.label}>New folder…</Text>
        <TextInput
          accessibilityLabel="New folder name"
          autoCapitalize="none"
          autoCorrect={false}
          onChangeText={setName}
          placeholder="Made inside the folder shown"
          placeholderTextColor={t.muted}
          style={{
            backgroundColor: t.card,
            borderColor: t.lineStrong,
            borderRadius: 12,
            borderWidth: 1,
            color: t.ink,
            fontFamily: fonts.regular,
            fontSize: 15,
            minHeight: 48,
            paddingHorizontal: 14,
          }}
          value={name}
        />
        <Button
          disabled={!listing || busy || name.trim() === ""}
          kind="ghost"
          label="Make folder and use it"
          onPress={() => {
            addFolderProject(name).catch(() => undefined);
          }}
          wide
        />
      </View>
    </View>
  );
}
