import {registerPlainText} from "@lexical/plain-text";
import Quill from 'quill';
import {createEditor, $createParagraphNode, $getRoot} from 'lexical';
import {Editor} from '@tiptap/core';
import StarterKit from '@tiptap/starter-kit';
window.Quill=Quill;
const make = name => {
  const element = document.createElement('div');
  element.id = name;
  document.body.append(element);
  return element;
};
const quill = new Quill(make("quill"));
const lexical = createEditor({namespace:"test",onError:e=>{throw e}});
const box = make("lexical");
box.contentEditable='true';
lexical.setRootElement(box);
registerPlainText(lexical);
lexical.update(() => {$getRoot().append($createParagraphNode())});
const tip = new Editor({element:make("tip"),extensions:[StarterKit],content:"<p></p>"});
window.editors = {
  quill: {el:quill.root,get:()=>quill.getText().trim(),focus:()=>quill.focus()},
  lexical:{el:box,get:()=>lexical.getEditorState().read(()=>$getRoot().getTextContent()),focus:()=>lexical.focus()},
  tip:{el:tip.view.dom,get:()=>tip.getText(),focus:()=>tip.commands.focus()},
};
