# Working with a cluster

## Pick a cluster and a namespace

Pick the cluster at the top left. The dot in front of it is green when your login is valid. When
your login has expired, a **Log in** button shows up there. It runs `oc login --web`.

Click **Cluster** at the bottom left and pick a namespace (a project on OpenShift). The search
helps with long lists. The star marks a namespace as a favorite. Favorites stay at the top, and
ocdeck notifies you when a pod there crashes again and again.

## Pods

The **Pods** tab groups the pods by service. You can scale a service, restart it and delete
pods. Click a pod to open its details with the state of its containers, how the last run ended,
and its events. From there you get to the logs, the files and the terminal.

## Why a pod doesn't run

When a pod doesn't run, the reason is at the top of its details in one sentence. ocdeck
recognizes a missing Secret, a missing image, too little memory, a failing probe, no room in the
cluster and a used-up quota. After a crash it adds the last log lines before the crash. When no
pod gets created at all, for example because the namespace's quota is used up, the reason is
right below the name of the service.

![Why the pod doesn't run](screenshots/diagnosis.png)

## Logs and terminal

The log view follows the logs of several pods at once and has a filter. It also shows the logs of
the previous run. The terminal opens a shell in the pod.

## Files in a pod

Open the details of a pod and click **Files**.

![Files in a pod](screenshots/files.png)

- The view starts in the container's working directory. The tree is on the left. The selected
  folder is on the right, with size, modification date, permissions and owner.
- Type a path at the top left to jump there.
- Click a text file to open it. You can edit it and write it back with **Save** or Ctrl+S (⌘S).
- **Download** saves a file on your machine. A folder comes as a `.tar` archive.
- **Upload**, or dragging files into the view, puts them in the selected folder. If a file with
  that name exists, ocdeck asks first.
- If a pod has several containers, pick one at the top right.

![Editing a file in a pod](screenshots/file-edit.png)

If the file changed in the pod while you had it open, ocdeck asks before it saves over it. It also
asks before you switch to another file and lose unsaved changes.

When something doesn't work, ocdeck tells you why. Files from a ConfigMap or Secret are read-only
in the pod, and the container often runs as a user who can write only to some folders.

### How it works

ocdeck reads and writes files with `oc exec` and a short `sh` script in the container, the way
you would do it by hand. The paths go to the script as arguments and never into the script text,
so a file name never runs as a command. Every call shows up in the command history.

- The container needs `sh` and the usual tools (`stat`, `head`, `cat`). Images based on Alpine
  (busybox), Debian, Ubuntu or Red Hat UBI have them. To download a folder, the container also
  needs `tar`.
- Containers without a shell, like those from distroless images, can't be browsed. ocdeck says
  so instead of showing an empty list.
- The view shows text files up to 2 MB. Larger files and binary files can be downloaded, with no
  size limit.
- A folder shows at most 5000 entries.
- ocdeck acts with the permissions of the user in the container. It can't do what that user
  can't. On OpenShift this is usually a user without root rights.
- Changes apply to this one pod only. When it restarts, everything that isn't on a volume is
  gone. For a lasting change, the file belongs in the image, a ConfigMap or a volume.

## ConfigMaps and Secrets

The **Config** tab lists the ConfigMaps and Secrets of the namespace. Secret values show only
when you click them.

## Compare two namespaces

The **Compare** tab puts two namespaces side by side. It shows the versions of the services and
the differences in the ConfigMaps.

## Read-only mode

Open **Settings** (the sliders at the top left) and turn on **Read-only for this cluster**. ocdeck
then changes nothing in that cluster. There is no deleting, scaling, restarting, no terminal and
no changing files. Viewing, reading logs, downloading files and port forwards keep working.

## More

- Quick search with ⌘K or Ctrl+K.
- A notification when a forward breaks for good, or when a pod in a favorite namespace crashes
  again and again. You can turn notifications off in **Settings**.
- The history of every `oc` command that ocdeck ran.
