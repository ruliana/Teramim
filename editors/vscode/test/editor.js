// Runs inside VS Code (run.sh), with the packaged extension installed.
const assert = require("assert");
const vscode = require("vscode");

const until = async (what, get) => {
  for (let n = 0; n < 300; n++) {
    const value = await get();
    if (value) return value;
    await new Promise((resolve) => setTimeout(resolve, 200));
  }
  assert.fail(`waited a minute for ${what}`);
};

const test = async () => {
  const [folder] = vscode.workspace.workspaceFolders;
  const uri = vscode.Uri.joinPath(folder.uri, "shop", "cart.scm");
  const document = await vscode.workspace.openTextDocument(uri);
  const editor = await vscode.window.showTextDocument(document);
  assert.equal(document.languageId, "scheme");
  await vscode.extensions.getExtension("teramim.teramim").activate();

  const at = (text, plus = 0) => document.positionAt(document.getText().lastIndexOf(text) + plus);
  const ask = (command, ...args) => vscode.commands.executeCommand(command, uri, ...args);
  const replace = (from, to) =>
    editor.edit((edit) => edit.replace(new vscode.Range(at(from), at(from, from.length)), to));

  // Problems as you type, and gone when fixed.
  await replace("(tax n)))", "(tx n)))");
  const [problem] = await until("a problem", () => {
    const found = vscode.languages.getDiagnostics(uri);
    return found.length && found;
  });
  assert.match(problem.message, /tx/);
  assert.equal(problem.range.start.line, 7);
  await replace("(tx n)))", "(tax n)))");
  await until("no problem", () => vscode.languages.getDiagnostics(uri).length === 0);

  // Running code; then what the editor asks about it.
  await vscode.commands.executeCommand("teramim.load");
  const [hover] = await until("documentation", async () => {
    const found = await ask("vscode.executeHoverProvider", at("tax", 1));
    return found.length && found;
  });
  assert.match(hover.contents.map((c) => c.value).join("\n"), /The tax of N/);
  const [place] = await ask("vscode.executeDefinitionProvider", at("tax", 1));
  assert.equal((place.range ?? place.targetRange).start.line, 2);
  const { items } = await ask("vscode.executeCompletionItemProvider", at("tax", 2));
  assert.ok(items.some((item) => item.label === "tax"));

  // A form at the cursor: Ctrl+Enter's command.
  await editor.edit((edit) => edit.insert(document.positionAt(document.getText().length),
    '\n(call-with-output-file "ran" (lambda (port) (write (total 20) port)))\n'));
  editor.selection = new vscode.Selection(at("(call-with"), at("(call-with"));
  await vscode.commands.executeCommand("teramim.run");
  const ran = vscode.Uri.joinPath(folder.uri, "ran");
  const text = await until("the form's file", () => vscode.workspace.fs.readFile(ran).then(String, () => ""));
  assert.equal(text, "22");
  await vscode.commands.executeCommand("teramim.stop");
};

// `code` does not pass on how the tests ended: run.sh reads it here.
exports.run = async () => {
  const say = (text) => require("fs").writeFileSync(process.env.TERA_TEST_RESULT, text + "\n");
  await test().then(() => say("passed"), (error) => say(String(error.stack)));
};
