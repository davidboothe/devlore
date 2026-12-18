<!-- devlore:spec v1 {"type":"feature","ui":true} -->

## Goal
Editors can export a campaign as a zip of markdown files, one per post, so they can hand a campaign to a reviewer outside the studio or keep it under version control.

## Decisions
- Export is a zip of markdown files with front matter (david, simpler to diff than a single document). See AC1 and AC2.
- Files are named after the post's slug, so names stay stable when titles change (david). See AC2.
- An empty campaign can't be exported: there is nothing useful to hand over (author's call). See AC3.

## Constraints
- Export runs on the server; the browser only downloads the finished zip.
- A campaign of 500 posts exports in under 10 seconds.

## Visuals
The export dialog, opened from the campaign's menu:

![Export dialog](https://forge.example.com/acme/planner/raw/branch/devlore-assets/issues/42/designer/export-dialog.png)

## Diagrams
Exporting a campaign (AC1 to AC5):

```mermaid
sequenceDiagram
  actor Editor
  participant S as Studio
  Editor->>S: open export dialog (AC4)
  Editor->>S: click Export (AC5)
  S-->>Editor: 422 Nothing to export, when empty (AC3)
  S-->>Editor: zip, one file per post (AC1, AC2)
```

## Behavior and acceptance criteria

### Export file

**AC1.** *(unit)*
- GIVEN the Typical campaign
- WHEN it is exported
- THEN the zip holds one file per post, named as in the table below

  | Field | Written as |
  | --- | --- |
  | title | front matter `title` |
  | body | the file's markdown |

**AC2.** *(unit)*
- GIVEN a post with no title
- WHEN its campaign is exported
- THEN its file is named after the post's slug

**AC3.** *(route)*
- GIVEN the Empty campaign
- WHEN an export is requested
- THEN the response is 422 with the message "Nothing to export"

### Export dialog

**AC4.** *(story)*
- GIVEN the export dialog for the Typical campaign
- WHEN it opens
- THEN it shows the post count and an Export button, as in Visuals

**AC5.** *(qa)*
- GIVEN the Typical campaign open in the studio
- WHEN the editor clicks Export and opens the downloaded zip
- THEN every post is in it and reads as it does in the studio

## Data scenarios
- **Typical campaign**: 12 posts, 3 of them drafts, one with a title of 140 characters.
- **Empty campaign**: a campaign with no posts.

## Out of scope and deferred
- PDF export.
- Importing a zip back into the studio.

<details>
<summary>Original request</summary>

Editors keep asking for a way to get a campaign out of the studio. Let them export a campaign as a zip, one markdown file per post, so they can send it to a reviewer.

</details>
