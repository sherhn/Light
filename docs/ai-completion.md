# AI completion

After a short pause in typing, Light asks a completion-model server how the code at the caret could continue and shows the answer dimmed after the caret. Tab takes the suggestion into the text as one undo step; Escape throws it away, and so does any change to the editor. The first line is shown, and `… +N` marks that a Tab would bring in N more lines. Suggestions are off until they are turned on in Settings - AI.

## A server on this machine

The AI page of the settings offers a few setups from its catalog: an engine (the server program) and a model. Download installs both - the engine once, then the model - with the progress in the status bar, and every file is checked against the SHA-256 pinned in the catalog before it is put in place. Run starts the server on a port of its own, and the suggestions go to it when "Use the local server" is on; the server is stopped when the IDE closes, or by Stop.

The engine and the models are downloaded from their official sources (the engine's GitHub releases and the models' pages on Hugging Face), never repackaged by Light. Their licences (MIT for the engine, Apache-2.0 for the models of the catalog) are named in the question before anything is downloaded. The files land in the local data directory (`%LOCALAPPDATA%\Light\ai` on Windows), and Remove deletes a model again.

The models of the catalog are code models of 1.5B, 3B and 7B parameters; the smaller they are, the less memory they need (about 1 GB, 2 GB and 5 GB) and the faster they answer. The GPU layers are all asked for; a machine without a GPU reports what went wrong through the log shown on the page.

## A hosted server

A server on a remote machine works the same way: turn "Use the local server" off and fill in the address of a server that answers completion requests in the OpenAI-compatible completions format, the model's name and, if it asks for one, the access token.

## What is sent

Light sends the text before and after the caret and, when the project's index knows them, a few signatures of the names the file uses - nothing else, and nothing is kept afterwards. With a server on this machine, no code leaves the computer. The command Suggest Inline Completion (Alt+Slash) asks without waiting for the pause.

## Chat

The Chat tool window talks to the same model the settings point at (the local one when it runs). The whole conversation goes with every ask, the current file can ride along ("Attach the current file"), and the answers come as the model writes them. Clear forgets the conversation.
