# AI completion

After a short pause in typing, Light asks a completion-model server how the code at the caret could continue and shows the answer dimmed after the caret. Tab takes the suggestion into the text as one undo step; Escape throws it away, and so does any change to the editor. The first line is shown, and `… +N` marks that a Tab would bring in N more lines. Suggestions are off until they are turned on in Settings - AI.

The server is any one that answers completion requests in the OpenAI-compatible completions format. A local one (a model on this machine) needs no account: start it, keep Light's address at the default (it points at the usual local port), and put in the name of a code model of about 3B parameters - it answers in a couple of seconds and fits in about 2 GB of memory. A hosted server works the same way; those that ask for one take an access token on the same page.

Light sends the text before and after the caret and, when the project's index knows them, a few signatures of the names the file uses - nothing else, and nothing is kept afterwards. With a server on this machine, no code leaves the computer. The command Suggest Inline Completion (Alt+Slash) asks without waiting for the pause.
