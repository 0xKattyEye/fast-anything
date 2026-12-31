# Safety and privacy

## What stays protected

Fast Anything never edits your files. `find`, `check`, `compare` and `pr` run your command in private copies of the project.

**One exception:** `find --scenario` also starts your service in the project folder itself to time the requests. Whatever it writes there stays. Use test data.

## What is not protected

A private copy is not a sandbox. Commands run as you. They can read environment variables, use the network, call other programs and write outside the copy. Installed packages such as `node_modules` and `.venv` are shared with the copy. A database or service outside the project keeps what the command wrote.

- Run only code you trust, with test data and test accounts.
- Keep production credentials out of the environment.
- For unknown code, use a separate restricted account or a disposable virtual machine.

## What goes into a copy

Files ignored by Git stay out. Some files are left out even when Git tracks them, such as `.env` files, `.npmrc`, `.pypirc`, `.netrc`, SSH keys, `.ssh`, `.aws`, `.kube`, `.gnupg`, key stores, `*.pem`, `*.key` and Terraform state. Secrets in a file with another name are not recognized.

## Privacy

Fast Anything runs locally and sends no telemetry. Saved runs can hold source copies, command output, recorded arguments and reports. They are in `.fast-anything` in your home folder, or in `FAST_ANYTHING_HOME`. Check them before you share anything.

Your own command, its tools and package managers may use the network. The C# profiler fetches two packages from NuGet on first use.

To report a security problem, contact the maintainer privately, with made-up data.
