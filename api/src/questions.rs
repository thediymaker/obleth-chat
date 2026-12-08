//! Questions the model asks the person with a few choices each, shown as a card at
//! the end of the reply. The reply ends at the card; the person's answers arrive as
//! their next message, so an answer still works hours later or after a restart.

use serde_json::{json, Value};

pub const TOOL: &str = "ask_user";
const MAX_QUESTIONS: usize = 4;
const MAX_OPTIONS: usize = 6;

pub fn definition() -> Value {
    json!({"type":"function","function":{"name":TOOL,
        "description":"Ask the person one to four questions, each with a few choices, when their answer changes what you do next and you cannot reasonably assume it: which of several directions to take, a preference, or a missing detail. They pick from your options or write their own. Use it also for a question at the end of a reply, after what you could already give. Your reply ends with the questions, and their answers arrive as their next message. Do not ask what you can find out or decide sensibly yourself, and do not list the same options again in your text.",
        "parameters":{"type":"object","properties":{
            "questions":{"type":"array","minItems":1,"maxItems":MAX_QUESTIONS,"items":{"type":"object","properties":{
                "header":{"type":"string","description":"A label of one to three words, such as First task"},
                "question":{"type":"string","description":"The whole question, ending with a question mark"},
                "options":{"type":"array","minItems":2,"maxItems":MAX_OPTIONS,"items":{"type":"object","properties":{
                    "label":{"type":"string","description":"The choice, in a few words"},
                    "description":{"type":"string","description":"What choosing it means, in one sentence"},
                    "recommended":{"type":"boolean","description":"True for the one option you recommend, if any"}},
                    "required":["label"],"additionalProperties":false}},
                "multiple":{"type":"boolean","description":"True when the person may pick several options"}},
                "required":["question","options"],"additionalProperties":false}}},
        "required":["questions"],"additionalProperties":false}}})
}

fn text(value: &Value, max: usize) -> String {
    value
        .as_str()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .take(max)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Checks a call's arguments and returns the questions as the page shows them, or
/// what the model must fix.
pub fn parse(arguments: &str) -> Result<Vec<Value>, String> {
    let args = arguments_of(arguments)?;
    let items = args["questions"]
        .as_array()
        .filter(|q| !q.is_empty())
        .ok_or("Pass questions: a list of one to four questions.")?;
    if items.len() > MAX_QUESTIONS {
        return Err(format!("Ask at most {MAX_QUESTIONS} questions at once."));
    }
    let mut questions = vec![];
    for (n, item) in items.iter().enumerate() {
        let question = text(&item["question"], 300);
        if question.is_empty() {
            return Err(format!("Question {} has no text.", n + 1));
        }
        let mut options: Vec<Value> = vec![];
        let mut recommended = false;
        for option in item["options"].as_array().into_iter().flatten() {
            let label = text(&option["label"], 80);
            if label.is_empty() || options.iter().any(|o| o["label"] == label.as_str()) {
                continue;
            }
            // Only the first recommendation counts.
            let recommend = option["recommended"].as_bool() == Some(true) && !recommended;
            recommended |= recommend;
            options.push(json!({"label":label,"description":text(&option["description"], 240),"recommended":recommend}));
        }
        if options.len() < 2 {
            return Err(format!(
                "Question {} needs at least two different options.",
                n + 1
            ));
        }
        options.truncate(MAX_OPTIONS);
        let header = text(&item["header"], 30);
        questions.push(json!({
            "header": if header.is_empty() { format!("Question {}", n + 1) } else { header },
            "question": question,
            "options": options,
            "multiple": item["multiple"].as_bool() == Some(true),
        }));
    }
    Ok(questions)
}

/// A tool's arguments, or what the model must fix.
fn arguments_of(arguments: &str) -> Result<Value, String> {
    serde_json::from_str(arguments).map_err(|_| "The arguments were not valid JSON.".to_string())
}

/// The activity entry the page shows as the card.
pub fn entry(call_id: &str, questions: Vec<Value>) -> Value {
    let summary = if questions.len() == 1 {
        "Asked a question".to_string()
    } else {
        format!("Asked {} questions", questions.len())
    };
    json!({"id":call_id,"kind":"question","tool":TOOL,"status":"asked","summary":summary,"questions":questions})
}

/// What the model reads back: the turn ends here.
pub const SHOWN: &str = "The person sees your questions now. End your reply without repeating them; their answers arrive as their next message.";

/// Offered when the person may have workspaces but this chat has none: the model
/// asks for one, and the card's button turns it on and carries on.
pub const WORKSPACE_TOOL: &str = "request_workspace";

/// Said in the system prompt whenever ask_user is offered: from the tool list alone,
/// many models write their questions into the reply, where the person cannot pick.
pub const ASK_PROMPT: &str = "When you need the person to choose or tell you something before you can go on well, ask with ask_user instead of writing the questions in your reply: they answer by picking an option. That includes a reply that gives what it can and ends by asking which of several directions to take or for a missing detail: write the rest, then put that question and its choices in ask_user, not in the text. Ask only what changes what you do. To get a workspace, call request_workspace rather than asking.";
/// Said in the system prompt while the tool is offered: from the tool list alone,
/// models tell the person they cannot run code, or act out the program's output.
pub const WORKSPACE_PROMPT: &str = "This chat has no workspace yet, so you cannot run code, open a terminal or keep files. One can be turned on: when the person wants something built, run, tested or previewed, or asks for the workspace or a terminal, call request_workspace. Do not say you are unable to run code, and never give a program's output that did not come from running it: not acted out, and not worked out by hand either, since hashes, random values and long calculations written out that way are wrong.";

pub fn workspace_definition() -> Value {
    json!({"type":"function","function":{"name":WORKSPACE_TOOL,
        "description":"Ask the person to turn on a workspace for this chat: a project folder in their own Linux container where you can write files, run commands and code, and show a live preview. Call it when the request needs that, such as building or running an app, running code or experiments, keeping files, or research, and you cannot do it well without one. Do not call it for questions you can answer in text. Your reply ends with a button that turns the workspace on; once they press it, you continue in their next message with the workspace tools.",
        "parameters":{"type":"object","properties":{
            "reason":{"type":"string","description":"Why this needs a workspace, in one short sentence the person reads, such as \"To build the app and show you a live preview.\""}},
        "required":["reason"],"additionalProperties":false}}})
}

/// The card for a workspace request, or what the model must fix.
pub fn workspace_entry(call_id: &str, arguments: &str) -> Result<Value, String> {
    let args = arguments_of(arguments)?;
    let reason = text(&args["reason"], 240);
    Ok(
        json!({"id":call_id,"kind":"workspace","tool":WORKSPACE_TOOL,"status":"asked","summary":"Asked for a workspace","reason":reason}),
    )
}

/// Offered when the person may run research but this chat isn't doing any: the
/// model can suggest it, and the card's button sets the chat up for research.
pub const RESEARCH_TOOL: &str = "suggest_research";

/// Said in the system prompt while the tool is offered: from the tool list alone, models
/// start a long tuning job in the chat itself, where nothing keeps or compares the tries,
/// and when data or a baseline has to be made first, they make it and never offer research.
pub const RESEARCH_PROMPT: &str = "When the person wants something pushed as far as it will go over many measured tries, such as tuning or optimizing for speed, accuracy, size or cost, a parameter sweep, or a run left going overnight, call suggest_research as your first step for that request: before writing code, making data, building a baseline or measuring anything here, even when that setup has to come first, since the research project sets those up too. If the person turns it down, do the work here. A research project keeps each try on its own branch, runs them the same way and charts the results; work done in a plain chat keeps none of that.";

pub fn research_definition() -> Value {
    json!({"type":"function","function":{"name":RESEARCH_TOOL,
        "description":"Suggest turning this into a research project, where you try several alternatives as git branches, run each with the same command, and keep the best result as the starting point of the next round. Suggest it only when the person wants something measurably better (faster, more accurate, smaller, cheaper) and getting there takes several tries that can be measured by one number, not for a question with a known answer or a one-off change. The person sees a card with a button that moves the chat into a project, turns on a workspace and starts setting up the research. Your reply ends at the card.",
        "parameters":{"type":"object","properties":{
            "goal":{"type":"string","description":"What to improve, in one short sentence, such as \"Make decode at least 5% faster on this node\""},
            "metric":{"type":"string","description":"The number that decides it, such as \"decode tokens per second, higher is better\""}},
        "required":["goal"],"additionalProperties":false}}})
}

/// The card for a research suggestion, or what the model must fix. `in_project` says
/// the chat's own project can hold the research; otherwise the button makes a new
/// project for it.
pub fn research_entry(call_id: &str, arguments: &str, in_project: bool) -> Result<Value, String> {
    let args = arguments_of(arguments)?;
    Ok(
        json!({"id":call_id,"kind":"research","tool":RESEARCH_TOOL,"status":"asked","summary":"Suggested research","goal":text(&args["goal"], 200),"metric":text(&args["metric"], 120),"inProject":in_project}),
    )
}

/// Offered in a chat that isn't in a project: the model can suggest starting a project
/// for ongoing work, and the card's button opens New project filled in and moves the
/// chat into it.
pub const PROJECT_TOOL: &str = "suggest_project";

/// Said in the system prompt while the tool is offered: from the tool list alone, models
/// never suggest one, and people with work that spans many chats keep starting over.
pub const PROJECT_PROMPT: &str = "Chat keeps ongoing work in projects: a project's chats share its instructions, knowledge collections, saved items and code, so a new chat there starts with what the earlier ones set up. When the person describes work they will come back to over many chats, such as a thesis or paper, a course they teach or take, a lab's ongoing analysis, a grant, or an app or tool they will keep building, and especially when they give standing context (their topic, data, style, rules or deadlines) that every later chat would need, call suggest_project with a name and the instructions those chats should follow, then end your reply. Suggest it at most once, not for a one-off question or task, and not when research, an app or starting a paper or slides fits better, since those make their own project. If the person turns it down, carry on here.";

pub fn project_definition() -> Value {
    json!({"type":"function","function":{"name":PROJECT_TOOL,
        "description":"Suggest starting a project for this chat. The person sees a card with the project's name, what it is for and its instructions, and a button that opens New project filled in with them and moves this chat into it. Your reply ends at the card; if they start it, their next message says so and you carry on in the project.",
        "parameters":{"type":"object","properties":{
            "name":{"type":"string","description":"A short name, such as \"Coral bleaching thesis\""},
            "description":{"type":"string","description":"What the project is for, in one sentence"},
            "instructions":{"type":"string","description":"Standing instructions every chat in the project follows: the context the person gave (topic, data, audience, style, rules, deadlines), written to the model, in a few short lines. Leave it empty when they gave none."}},
        "required":["name"],"additionalProperties":false}}})
}

/// The card for a project suggestion, or what the model must fix.
pub fn project_entry(call_id: &str, arguments: &str) -> Result<Value, String> {
    let args = arguments_of(arguments)?;
    let name = text(&args["name"], 80);
    if name.is_empty() {
        return Err("Give the project a name.".into());
    }
    Ok(
        json!({"id":call_id,"kind":"project","tool":PROJECT_TOOL,"status":"asked","summary":"Suggested a project","name":name,"description":text(&args["description"], 300),"instructions":text(&args["instructions"], 2000)}),
    )
}

/// True once an earlier reply in the chat suggested a project, started or not: a chat
/// gets one suggestion, so a "not now" is not met with another card.
pub fn project_suggested(messages: &[crate::store::Message]) -> bool {
    messages.iter().any(|m| {
        m.activity
            .as_array()
            .is_some_and(|steps| steps.iter().any(|s| s["kind"] == "project"))
    })
}

pub const PROJECT_SHOWN: &str = "The person sees a card suggesting the project, with a button to start it. End your reply now in at most one short sentence, without repeating the name or instructions; if they start it, their next message says so and you carry on with the task in the project.";

/// Offered where a paper or slides could start: in the chat's project, or from a saved
/// chat outside one. The card's button starts it on the project's Paper tab, in a new
/// project when the chat has none.
pub const PAPER_TOOL: &str = "suggest_paper";

/// The longest text a card carries for a paper's main file or its references.
const MAX_PAPER_TEXT: usize = crate::code::write::MAX_TEXT;

/// Said in the system prompt while the tool is offered: without it, models take a paper
/// for LaTeX to write out in the reply, ask which compiler to use, and never mention
/// the Paper tab. `workspace` adds how files already written there get to the tab.
pub fn paper_prompt(workspace: bool, existing: bool) -> String {
    let mut prompt = String::from("Chat has a place for papers and slides: a project's Paper tab, where a LaTeX paper or a talk's slides (Beamer, or Marp in Markdown) are files in the project's code that everyone in the project writes, builds to a PDF and discusses in comments in the margin. When the person asks you to write, draft or start a paper, an article or report in LaTeX, or slides for a talk, call suggest_paper instead of writing the LaTeX out in your reply: give a title and a template, and the main file's whole text when they said what it is about or asked for a sample. Do not ask which compiler to use: the Paper tab builds with pdfLaTeX, unless one of the main file's first lines is `% !TEX program = xelatex` or `% !TEX program = lualatex`. A question about LaTeX, or a snippet of it, is answered here as usual. If the person turns the card down, write it here.");
    if existing {
        prompt.push_str(" That is for starting a new one: a paper or slides this project already has is read and changed with paper_read and paper_edit, with no card.");
    }
    if workspace {
        prompt.push_str(" A paper or deck you already wrote as files in this workspace goes to the Paper tab as it is: call suggest_paper with main set to its .tex file (or a Marp deck's .md file) and no template or text, and the card's button syncs this workspace with the project first.");
    }
    prompt
}

/// `workspace` says the chat has one, so a file written there can be the main file.
pub fn paper_definition(workspace: bool) -> Value {
    let mut definition = json!({"type":"function","function":{"name":PAPER_TOOL,
        "description":"Suggest starting a paper or slides on a project's Paper tab. The person sees a card with the title and what it starts from, and a button that starts it: in this chat's project, or in a new project this chat moves into. There they write it in the browser, build the PDF and comment in the margin. Your reply ends at the card; if they start it, their next message says so.",
        "parameters":{"type":"object","properties":{
            "title":{"type":"string","description":"The paper's or talk's title, such as \"Queue wait times on a shared cluster\""},
            "kind":{"type":"string","enum":["paper","slides"],"description":"paper (the default) or slides"},
            "template":{"type":"string","enum":["article","acm","ieee","beamer","marp"],"description":"What it starts from. A paper: article (a plain one-column article, the default), acm (acmart in sigconf) or ieee (IEEEtran in conference mode). Slides: marp (Markdown, drawn in the browser, the default) or beamer (LaTeX, built to a PDF)."},
            "text":{"type":"string","description":"The main file's whole text, ready to build, in place of the template's own skeleton: a complete LaTeX document in the template's class, from \\documentclass to \\end{document}, or for marp a Markdown deck whose front matter has `marp: true`, with --- between slides. Leave it out to start from the skeleton. A paper that cites ends with \\bibliographystyle (plain for article, ACM-Reference-Format for acm, IEEEtran for ieee) and \\bibliography{refs}, and every \\cite key is an entry in references. Include no figure file that does not exist yet."},
            "references":{"type":"string","description":"A paper's refs.bib, when text cites anything: one BibTeX entry for each key it cites. Only works you are sure exist."}},
        "required":["title"],"additionalProperties":false}}});
    if workspace {
        definition["function"]["parameters"]["properties"]["main"] = json!({"type":"string","description":"Instead of template and text: the path in the project folder of a file already written in this workspace to use as the main file, such as paper/main.tex. A .tex file for a paper or Beamer slides, a .md file for Marp slides."});
    }
    definition
}

/// The card for a paper suggestion, or what the model must fix. `in_project` says the
/// chat's own project takes it; otherwise the button makes a new project. `workspace`
/// says the chat has one, whose files `main` may name.
pub fn paper_entry(
    call_id: &str,
    arguments: &str,
    in_project: bool,
    workspace: bool,
) -> Result<Value, String> {
    let args = arguments_of(arguments)?;
    let title = text(&args["title"], crate::paper::MAX_TITLE);
    if title.is_empty() {
        return Err("Give the paper a title.".into());
    }
    let slides = match args["kind"].as_str().unwrap_or("paper") {
        "paper" => false,
        "slides" => true,
        _ => return Err("kind is paper or slides.".into()),
    };
    let what = if slides { "slides" } else { "paper" };
    let whole = |key: &str| -> Result<String, String> {
        let value = args[key].as_str().unwrap_or("");
        if value.len() > MAX_PAPER_TEXT {
            return Err(format!("{key} may be up to 500,000 bytes."));
        }
        if value.trim().is_empty() {
            return Ok(String::new());
        }
        Ok(value.replace('\0', ""))
    };
    let (body, references) = (whole("text")?, whole("references")?);
    let mut entry = json!({"id":call_id,"kind":"paper","tool":PAPER_TOOL,"status":"asked","summary":format!("Suggested {}", if slides { "slides" } else { "a paper" }),"title":title,"what":what,"inProject":in_project});
    let main = args["main"].as_str().unwrap_or("").trim();
    if !main.is_empty() {
        if !workspace {
            return Err("main names a file in a workspace, and this chat has none. Give template and text instead.".into());
        }
        if args["template"].as_str().is_some_and(|t| !t.is_empty())
            || !body.is_empty()
            || !references.is_empty()
        {
            return Err("Give main alone, for files already in the workspace, or template and text without main.".into());
        }
        let path = crate::code::write::normalize(main).map_err(|_| {
            "main is a path inside the project folder, such as paper/main.tex.".to_string()
        })?;
        let format = match (slides, crate::code::write::extension(&path).as_str()) {
            (false, "tex") => Value::Null,
            (true, "tex") => json!("beamer"),
            (true, "md") => json!("marp"),
            (false, _) => return Err("A paper's main file is a .tex file.".into()),
            (true, _) => return Err("Slides are a .tex file (Beamer) or a .md file (Marp).".into()),
        };
        entry["main"] = json!(path);
        entry["format"] = format;
        return Ok(entry);
    }
    let template = match (slides, args["template"].as_str().unwrap_or("")) {
        (false, "") => "article",
        (true, "") => "marp",
        (false, t @ ("article" | "acm" | "ieee")) | (true, t @ ("beamer" | "marp")) => t,
        (false, _) => return Err("A paper starts from article, acm or ieee.".into()),
        (true, _) => return Err("Slides start from beamer or marp.".into()),
    };
    if !body.is_empty() {
        let complete = if template == "marp" {
            body.contains("marp: true")
        } else {
            body.contains("\\documentclass") && body.contains("\\end{document}")
        };
        if !complete {
            return Err(if template == "marp" {
                "text must be the whole Marp deck, with `marp: true` in its front matter.".into()
            } else {
                "text must be the whole LaTeX document, from \\documentclass to \\end{document}."
                    .into()
            });
        }
        entry["text"] = json!(body);
    }
    if !references.is_empty() {
        if slides {
            return Err("Slides have no refs.bib; leave references out.".into());
        }
        entry["references"] = json!(references);
    }
    entry["template"] = json!(template);
    entry["format"] = if slides { json!(template) } else { Value::Null };
    Ok(entry)
}

pub const PAPER_SHOWN: &str = "The person sees a card with the paper or slides and a button to start it. End your reply now in at most one short sentence, without repeating its text; once started it is on the project's Paper tab, where they write it, build the PDF and comment.";

/// Offered to administrators: the model can suggest turning what the person describes
/// into an app, and the card's button makes the project and app with its steps.
pub const APP_TOOL: &str = "suggest_app";

/// Said in the system prompt while the tool is offered: from the tool list alone, models
/// say they cannot host anything and send the person off to build a server.
pub const APP_PROMPT: &str = "Chat can turn a project into an app: a set of steps over typed inputs (models, the project's knowledge collections, JavaScript, rules, HTTP requests) that answers one request at a time, over an HTTP API with a key and on a chat page. When the person wants something that takes a question or input and gives back an answer, for others or for other programs, such as an assistant over their documents, an API for their lab, or a tool for their group, call suggest_app with a first version of its steps instead of saying you cannot host or expose it, or planning a server for them to run. An app is not a website: it cannot list, show or hand out files, serve pages or keep what people add. For a portal, a site for sharing files or data, or a dashboard, build it in a workspace instead, and deploy it on the person's cluster only when they ask.";

pub fn app_definition() -> Value {
    json!({"type":"function","function":{"name":APP_TOOL,
        "description":"Suggest making an app. The person sees a card with the app's name and steps and a button that creates it, in this chat's project or in a new one, together with a knowledge collection for its documents if it needs one; they then add documents, try it and publish it from the project's App tab. Your reply ends at the card.\n\nThe definition is {inputs, steps}. inputs: [{name, type: text|number|boolean|json, required, description}]; names and step ids use lowercase letters, digits and _. Each step has type, id and title, plus:\n- agent: model (leave empty for this chat's model), instructions, prompt, json (true to read the reply as JSON)\n- search: query, limit (searches the project's knowledge)\n- code: code (a JavaScript function body that returns a value; it reads inputs, steps, item and index, with no network or files)\n- decide: model, question, input, paths: [{name, description, steps}], otherwise: [steps]; the model picks one path\n- if: paths: [{when: [{value, test: is_empty|not_empty|equals|not_equals|contains|more_than|less_than, to}], steps}], otherwise: [steps]\n- for_each: items, steps, concurrency\n- http: method, url, headers, body (public addresses only)\n- response: value (what the app answers; ends the run)\nText reads earlier results with references such as {{inputs.question}}, {{steps.search}} and {{item}}; a string that is only a reference takes the value itself. A chatbot over documents is usually search, then agent with the passages in its prompt, then response.",
        "parameters":{"type":"object","properties":{
            "name":{"type":"string","description":"The app's name, such as \"Assay Lab assistant\""},
            "description":{"type":"string","description":"What it does, in one sentence"},
            "documents":{"type":"boolean","description":"True when it answers from documents the person will upload"},
            "definition":{"type":"object","description":"The inputs and steps, as described above"}},
        "required":["name","description","definition"],"additionalProperties":false}}})
}

/// Fills an empty or missing model on agent and decide steps with the chat's own.
fn fill_models(steps: Option<&mut Value>, model: &str) {
    for step in steps.and_then(Value::as_array_mut).into_iter().flatten() {
        let Some(step) = step.as_object_mut() else {
            continue;
        };
        if matches!(
            step.get("type").and_then(Value::as_str),
            Some("agent" | "decide")
        ) && step
            .get("model")
            .and_then(Value::as_str)
            .is_none_or(|m| m.trim().is_empty())
        {
            step.insert("model".into(), json!(model));
        }
        fill_models(step.get_mut("steps"), model);
        fill_models(step.get_mut("otherwise"), model);
        for path in step
            .get_mut("paths")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            fill_models(path.get_mut("steps"), model);
        }
    }
}

/// The card for an app suggestion, or what the model must fix. `in_project` says the
/// chat's own project takes the app; otherwise the button makes a new project.
pub fn app_entry(
    call_id: &str,
    arguments: &str,
    model: &str,
    in_project: bool,
) -> Result<Value, String> {
    let args = arguments_of(arguments)?;
    let name = text(&args["name"], 120);
    if name.is_empty() {
        return Err("Give the app a name.".into());
    }
    let mut definition = args["definition"].clone();
    if !definition.is_object() {
        return Err("Pass definition: an object with inputs and steps.".into());
    }
    fill_models(definition.get_mut("steps"), model);
    let parsed: crate::apps::engine::Definition = serde_json::from_value(definition)
        .map_err(|e| format!("The definition does not fit the format: {e}"))?;
    parsed.validate()?;
    if parsed.steps.is_empty() {
        return Err("Give the app at least one step.".into());
    }
    Ok(
        json!({"id":call_id,"kind":"app","tool":APP_TOOL,"status":"asked","summary":"Suggested an app","name":name,"description":text(&args["description"], 300),"documents":args["documents"].as_bool() == Some(true),"definition":parsed,"inProject":in_project}),
    )
}

pub const APP_SHOWN: &str = "The person sees a card with the app and a button to create it. End your reply now in at most one short sentence, without repeating the steps; once it is created they add documents, try it and publish it from the project's App tab.";

pub const WORKSPACE_SHOWN: &str = "The person sees a button to turn on a workspace for this chat. End your reply now in at most one short sentence, without repeating the reason; when they turn it on, their next message continues the task and you will have the workspace tools.";

pub const RESEARCH_SHOWN: &str = "The person sees a card suggesting research, with a button to start it. End your reply now in at most one short sentence, without repeating the goal; if they start it, their next message asks you to set the research up and you will have the workspace and research tools.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_workspace_request_carries_a_short_reason() {
        let entry = workspace_entry(
            "call_1",
            &json!({"reason":"To build the app\u{7} and show a preview."}).to_string(),
        )
        .unwrap();
        assert_eq!(entry["kind"], "workspace");
        assert_eq!(entry["reason"], "To build the app and show a preview.");
        assert_eq!(workspace_entry("call_2", "{}").unwrap()["reason"], "");
    }

    #[test]
    fn a_project_suggestion_needs_a_name_and_keeps_its_instructions() {
        let entry = project_entry(
            "call_1",
            &json!({"name":"Coral thesis","description":"My PhD thesis.","instructions":"Cite in APA.\nUse British spelling."}).to_string(),
        )
        .unwrap();
        assert_eq!(entry["kind"], "project");
        assert_eq!(entry["name"], "Coral thesis");
        assert_eq!(entry["instructions"], "Cite in APA.\nUse British spelling.");
        assert!(project_entry("call_2", &json!({"name":" "}).to_string()).is_err());
        assert!(project_entry("call_3", "not json").is_err());
    }

    #[test]
    fn a_paper_suggestion_starts_from_a_template_with_its_text() {
        let latex =
            "\\documentclass{article}\n\\begin{document}\nHello~\\cite{k}\n\\end{document}\n";
        let entry = paper_entry(
            "call_1",
            &json!({"title":"Queue waits","text":latex,"references":"@misc{k, title={K}}"})
                .to_string(),
            true,
            false,
        )
        .unwrap();
        assert_eq!(entry["kind"], "paper");
        assert_eq!(entry["what"], "paper");
        assert_eq!(entry["template"], "article");
        assert_eq!(entry["text"], latex);
        assert_eq!(entry["references"], "@misc{k, title={K}}");
        assert_eq!(entry["inProject"], true);
        assert!(entry["format"].is_null());
        // Slides default to Marp, and a skeleton is the start when no text is given.
        let deck = paper_entry(
            "call_2",
            &json!({"title":"The talk","kind":"slides"}).to_string(),
            false,
            false,
        )
        .unwrap();
        assert_eq!(deck["what"], "slides");
        assert_eq!(deck["template"], "marp");
        assert_eq!(deck["format"], "marp");
        assert!(deck.get("text").is_none());
        assert_eq!(deck["summary"], "Suggested slides");
    }

    #[test]
    fn a_paper_suggestion_says_what_to_fix() {
        let bad = |args: Value, workspace: bool| {
            paper_entry("call_1", &args.to_string(), true, workspace).unwrap_err()
        };
        assert!(bad(json!({"title":" "}), false).contains("title"));
        assert!(bad(json!({"title":"T","kind":"poster"}), false).contains("paper or slides"));
        assert!(bad(json!({"title":"T","template":"marp"}), false).contains("article, acm or ieee"));
        assert!(
            bad(json!({"title":"T","kind":"slides","template":"acm"}), false)
                .contains("beamer or marp")
        );
        // A fragment, or text cut off before its end, is not a paper.
        assert!(
            bad(json!({"title":"T","text":"\\section{Intro} Hello"}), false)
                .contains("\\documentclass")
        );
        assert!(
            bad(json!({"title":"T","kind":"slides","text":"# Slide"}), false)
                .contains("marp: true")
        );
        assert!(bad(
            json!({"title":"T","kind":"slides","template":"beamer","references":"@misc{k}"}),
            false
        )
        .contains("refs.bib"));
        assert!(bad(json!({"title":"T","text":"x".repeat(500_001)}), false).contains("500,000"));
    }

    #[test]
    fn a_paper_suggestion_can_use_a_file_in_the_workspace() {
        let entry = paper_entry(
            "call_1",
            &json!({"title":"Queue waits","main":"./paper//main.tex"}).to_string(),
            false,
            true,
        )
        .unwrap();
        assert_eq!(entry["main"], "paper/main.tex");
        assert!(entry.get("template").is_none());
        let deck = paper_entry(
            "call_2",
            &json!({"title":"Talk","kind":"slides","main":"talk/slides.md"}).to_string(),
            true,
            true,
        )
        .unwrap();
        assert_eq!(deck["format"], "marp");
        let bad = |args: Value, workspace: bool| {
            paper_entry("call_3", &args.to_string(), true, workspace).unwrap_err()
        };
        assert!(bad(json!({"title":"T","main":"main.tex"}), false).contains("has none"));
        assert!(bad(json!({"title":"T","main":"../main.tex"}), true).contains("inside the project"));
        assert!(bad(json!({"title":"T","main":"notes.md"}), true).contains(".tex"));
        assert!(bad(
            json!({"title":"T","main":"main.tex","template":"acm"}),
            true
        )
        .contains("alone"));
        // Only a chat with a workspace is told about main.
        assert!(
            paper_definition(false)["function"]["parameters"]["properties"]
                .get("main")
                .is_none()
        );
        assert!(paper_definition(true)["function"]["parameters"]["properties"]["main"].is_object());
        assert!(!paper_prompt(false, false).contains("main set to"));
        assert!(paper_prompt(true, false).contains("main set to"));
        // Where the project has a paper already, starting one is told apart from changing it.
        assert!(!paper_prompt(false, false).contains("paper_edit"));
        assert!(paper_prompt(false, true).contains("changed with paper_read and paper_edit"));
    }

    #[test]
    fn a_research_suggestion_carries_its_goal_and_metric() {
        let entry = research_entry(
            "call_1",
            &json!({"goal":"Make decode faster","metric":"tokens per second"}).to_string(),
            false,
        )
        .unwrap();
        assert_eq!(entry["kind"], "research");
        assert_eq!(entry["goal"], "Make decode faster");
        assert_eq!(entry["metric"], "tokens per second");
        assert_eq!(entry["inProject"], false);
        assert_eq!(research_entry("call_2", "{}", true).unwrap()["metric"], "");
    }

    #[test]
    fn every_suggestion_says_what_to_fix_when_its_arguments_are_not_json() {
        let bad = "The arguments were not valid JSON.";
        assert_eq!(workspace_entry("call_1", "not json").unwrap_err(), bad);
        assert_eq!(research_entry("call_1", "{", false).unwrap_err(), bad);
        assert_eq!(project_entry("call_1", "[").unwrap_err(), bad);
        assert_eq!(app_entry("call_1", "", "model", true).unwrap_err(), bad);
        assert_eq!(parse("not json").unwrap_err(), bad);
    }

    #[test]
    fn an_app_suggestion_gets_the_chat_model_and_explains_bad_steps() {
        let arguments = json!({"name":"Assay Lab","description":"Answers from the lab's protocols","documents":true,"definition":{
            "inputs":[{"name":"question","type":"text","required":true}],
            "steps":[{"type":"search","id":"search","query":"{{inputs.question}}"},
                {"type":"decide","id":"route","input":"{{inputs.question}}","paths":[{"name":"Samples","steps":[{"type":"agent","id":"agent","model":"","prompt":"{{steps.search}}"}]}]},
                {"type":"response","id":"answer","value":"{{steps.route}}"}]}})
        .to_string();
        let entry = app_entry("call_1", &arguments, "glm-5-3", true).unwrap();
        assert_eq!(entry["kind"], "app");
        assert_eq!(entry["documents"], true);
        assert_eq!(entry["inProject"], true);
        assert_eq!(entry["definition"]["steps"][1]["model"], "glm-5-3");
        assert_eq!(
            entry["definition"]["steps"][1]["paths"][0]["steps"][0]["model"],
            "glm-5-3"
        );
        let unknown =
            json!({"name":"A","description":"","definition":{"steps":[{"type":"email","id":"x"}]}})
                .to_string();
        assert!(app_entry("c", &unknown, "m", false)
            .unwrap_err()
            .contains("does not fit"));
        let bad_id = json!({"name":"A","description":"","definition":{"steps":[{"type":"code","id":"Shape","code":"return 1;"}]}}).to_string();
        assert!(app_entry("c", &bad_id, "m", false)
            .unwrap_err()
            .contains("Shape"));
        let empty = json!({"name":"A","description":"","definition":{"steps":[]}}).to_string();
        assert!(app_entry("c", &empty, "m", false).is_err());
        assert!(app_entry("c", "{}", "m", false).is_err());
    }

    #[test]
    fn keeps_good_questions_and_explains_bad_ones() {
        let questions = parse(
            &json!({"questions":[{"header":"First task","question":"Which first?","options":[
            {"label":"Find it","description":"Search everything","recommended":true},
            {"label":"Critique","recommended":true},
            {"label":"Find it"}]}]})
            .to_string(),
        )
        .unwrap();
        let options = questions[0]["options"].as_array().unwrap();
        assert_eq!(options.len(), 2, "duplicates are dropped");
        assert_eq!(options[0]["recommended"], true);
        assert_eq!(options[1]["recommended"], false, "one recommendation");
        assert_eq!(questions[0]["multiple"], false);
        assert!(
            parse(r#"{"questions":[{"question":"Which?","options":[{"label":"A"}]}]}"#)
                .unwrap_err()
                .contains("two different options")
        );
        assert!(parse(r#"{"questions":[]}"#).is_err());
        assert!(parse("not json").is_err());
        let untitled = parse(
            r#"{"questions":[{"question":"Which?","options":[{"label":"A"},{"label":"B"}]}]}"#,
        )
        .unwrap();
        assert_eq!(untitled[0]["header"], "Question 1");
    }
}
