# Teramim for VS Code

Scheme files with [Teramim](https://github.com/ruliana/Teramim): what is
wrong as you type, completion, documentation, definitions, and running
code. It starts `tera-repl lsp`; the setting `teramim.command` names the
program when it is not on `PATH`.

- **Run this form** (Ctrl+Enter, Cmd+Enter on macOS) runs the top-level
  form at the cursor and shows its value or its error; more than
  one line goes to the output panel.
- **Run the file** runs the file, saved or not.
- **Stop what runs** interrupts either.

When a REPL (`tera`) runs in the folder that is open, say in VS Code's
terminal, all of this happens in that program.

Build it with `npm ci && npm run package`; install it with
`code --install-extension teramim-vscode.vsix`.
