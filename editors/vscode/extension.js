// Starts Teramim's language server, `tera-repl lsp`, for Scheme files.
// What it knows is in runtime/lib/teramim/lsp.scm; here are only the
// commands that name the editor's file and line.
const vscode = require("vscode");
const { LanguageClient, MessageType, ShowMessageNotification } = require("vscode-languageclient/node");

let client;

exports.activate = async (context) => {
  const command = vscode.workspace.getConfiguration("teramim").get("command");
  client = new LanguageClient(
    "teramim",
    "Teramim",
    { command, args: ["lsp"] },
    { documentSelector: [{ language: "scheme", scheme: "file" }] },
  );
  const here = () => vscode.window.activeTextEditor;
  const uri = (editor) => client.code2ProtocolConverter.asUri(editor.document.uri);
  const send = (name, ...args) =>
    client.sendRequest("workspace/executeCommand", { command: name, arguments: args });
  const commands = {
    "teramim.run": () => here() && send("tera.run", uri(here()), here().selection.active.line),
    "teramim.load": () => here() && send("tera.load", uri(here())),
    "teramim.stop": () => send("tera.stop"),
  };
  for (const [name, run] of Object.entries(commands))
    context.subscriptions.push(vscode.commands.registerCommand(name, run));
  try {
    await client.start();
  } catch (error) {
    vscode.window.showErrorMessage(
      `${command} did not start. Install Teramim, or name the program in the setting teramim.command.`);
    throw error;
  }
  // A notice shows one line: longer results and error reports go to the
  // output panel.
  client.onNotification(ShowMessageNotification.type, ({ type, message }) => {
    if (message.includes("\n")) {
      client.outputChannel.appendLine(message + "\n");
      client.outputChannel.show(true);
    } else if (type === MessageType.Error) vscode.window.showErrorMessage(message);
    else vscode.window.showInformationMessage(message);
  });
};

exports.deactivate = () => client?.stop();
