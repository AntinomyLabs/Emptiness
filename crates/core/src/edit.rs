//! `edit FILE`, a program for the model's commands: it replaces lines of a file with others.
//!
//! A script that replaces text it does not find changes nothing and says nothing, and the mistake shows much later.
//! Here the old lines have to be in the file exactly once. If they are not, the file stays as it is, and the answer
//! says what is there instead.
//!
//! The new text goes to a file beside it, which then takes its place: whoever reads the file meanwhile finds it as it
//! was or as it is now, never half written. If someone else changed the file in the meantime, nothing is written.

use std::fs;
use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, chown};
use std::path::Path;

const USAGE: &str = "\
usage: edit FILE <<'EOF'
<<<<<<<
lines as they are in the file
=======
lines to put there
>>>>>>>
EOF
There can be several such blocks. All of them are applied, or none.";

pub const NAME: &str = "edit";

struct Block<'a> {
    old: Vec<&'a str>,
    new: Vec<&'a str>,
}

/// The program. Returns what it prints, or why nothing was changed.
pub fn run(args: &[String]) -> Result<String, String> {
    let [file] = args else { return Err(USAGE.into()) };
    let mut input = String::new();
    io::stdin().read_to_string(&mut input).map_err(|e| e.to_string())?;
    let text = fs::read_to_string(file).map_err(|e| format!("edit: {file}: {e}"))?;
    let failed = |why: String| format!("edit: {file}: {why}\nNothing was changed.");
    let (new, places) = parse(&input).and_then(|blocks| apply(text.clone(), &blocks)).map_err(failed)?;
    write(Path::new(file), &text, &new).map_err(|e| format!("edit: {file}: {e}"))?;
    let places: Vec<String> = places.iter().map(usize::to_string).collect();
    Ok(format!("{file}: changed at line {}", places.join(", ")))
}

/// Puts `new` in place of `old`, the text that was read, unless the file has changed since.
fn write(file: &Path, old: &str, new: &str) -> io::Result<()> {
    let changed = || io::Error::other("it was changed by something else meanwhile. Nothing was changed.");
    // A link stays a link: what changes is the file it leads to.
    let file = fs::canonicalize(file)?;
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let beside = file.with_file_name(format!(".{name}.edit-{}", std::process::id()));
    let written = fs::write(&beside, new).and_then(|()| {
        let was = fs::metadata(&file)?;
        // Root can give it back to its owner. Others own what they may write, or keep what they get.
        let _ = chown(&beside, Some(was.uid()), Some(was.gid()));
        fs::set_permissions(&beside, was.permissions())
    });
    if fs::read(&file)? != old.as_bytes() {
        let _ = fs::remove_file(&beside);
        return Err(changed());
    }
    match written.and_then(|()| fs::rename(&beside, &file)) {
        Ok(()) => Ok(()),
        // A folder that only the file in it may be written in.
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            let _ = fs::remove_file(&beside);
            fs::write(&file, new)
        }
        Err(e) => {
            let _ = fs::remove_file(&beside);
            Err(e)
        }
    }
}

fn parse(input: &str) -> Result<Vec<Block<'_>>, String> {
    let mut blocks = Vec::new();
    let mut lines = input.lines();
    while let Some(line) = lines.next() {
        if line.trim().is_empty() {
            continue;
        }
        let length = line.bytes().take_while(|b| *b == b'<').count();
        if length < 7 {
            return Err(format!("{line:?} is outside of a block\n{USAGE}"));
        }
        let number = blocks.len() + 1;
        let (middle, end) = ("=".repeat(length), ">".repeat(length));
        let mut until = |mark: &str| {
            let mut part = Vec::new();
            for line in lines.by_ref() {
                if line.trim_end() == mark || mark == end && line.starts_with(mark) {
                    return Ok(part);
                }
                part.push(line);
            }
            Err(format!("block {number} has no {mark}\n{USAGE}"))
        };
        let (old, new) = (until(&middle)?, until(&end)?);
        // One of the two is text, and there is no telling which.
        if new.iter().any(|line| line.trim_end() == middle) {
            return Err(format!(
                "block {number} has more than one line {middle}. Write its three marks with one more sign"
            ));
        }
        blocks.push(Block { old, new });
    }
    if blocks.is_empty() { Err(format!("there is no block\n{USAGE}")) } else { Ok(blocks) }
}

/// The text with every block applied, one after the other, and the lines where that was.
fn apply(mut text: String, blocks: &[Block]) -> Result<(String, Vec<usize>), String> {
    let mut places = Vec::new();
    for (i, block) in blocks.iter().enumerate() {
        let (changed, line) = replace(&text, block).map_err(|why| match blocks.len() {
            1 => why,
            many => format!("block {} of {many}: {why}", i + 1),
        })?;
        text = changed;
        places.push(line);
    }
    Ok((text, places))
}

fn replace(text: &str, Block { old, new }: &Block) -> Result<(String, usize), String> {
    if old.is_empty() {
        return Err("the old lines are missing. To add some, give the line beside the place as old and new".into());
    }
    if old == new {
        return Err("the new lines are the same as the old ones".into());
    }
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let bare: Vec<&str> = lines.iter().map(|l| l.trim_end_matches(['\n', '\r'])).collect();
    let found: Vec<usize> = (0..bare.len()).filter(|&at| bare[at..].starts_with(old)).collect();
    let at = match found[..] {
        [at] => at,
        [] => return Err(nearest(&bare, old)),
        _ => {
            let places: Vec<String> = found.iter().map(|at| (at + 1).to_string()).collect();
            let (times, places) = (found.len(), places.join(", "));
            return Err(format!(
                "the old lines are there {times} times, at line {places}. Add a line around the place"
            ));
        }
    };
    let (before, rest) = lines.split_at(at);
    let (replaced, after) = rest.split_at(old.len());
    // The last line may have none, and then the one before it tells.
    let ended = lines[..=at].iter().rfind(|line| line.ends_with('\n'));
    let ending = if ended.is_some_and(|line| line.ends_with("\r\n")) { "\r\n" } else { "\n" };
    let mut middle: String = new.iter().flat_map(|line| [*line, ending]).collect();
    if !new.is_empty() && !replaced[old.len() - 1].ends_with('\n') {
        middle.truncate(middle.len() - ending.len());
    }
    Ok((before.concat() + &middle + &after.concat(), at + 1))
}

/// Says where the old lines almost are.
fn nearest(lines: &[&str], old: &[&str]) -> String {
    let same = |a: &str, b: &str| a.split_whitespace().eq(b.split_whitespace());
    let fit = |at: usize| old.iter().zip(&lines[at..]).filter(|(o, l)| !o.trim().is_empty() && same(o, l)).count();
    // Of several that fit as well, the first.
    let best = (0..lines.len()).rev().max_by_key(|&at| fit(at)).filter(|&at| fit(at) > 0);
    let Some(at) = best else { return "the old lines are not there".into() };
    let wrong = (0..old.len()).find(|i| lines.get(at + i) != Some(&old[*i])).unwrap_or(0);
    let (line, wanted) = (at + wrong + 1, old[wrong]);
    let there = match lines.get(at + wrong) {
        Some(there) if same(there, wanted) => format!("{there:?}, with other spaces"),
        Some(there) => format!("{there:?}"),
        None => "after the end of the file".into(),
    };
    format!("the old lines are not there. They fit best at line {}, but not {wanted:?}: line {line} is {there}", at + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(text: &str, input: &str) -> Result<String, String> {
        apply(text.into(), &parse(input)?).map(|(text, _)| text)
    }

    #[test]
    fn lines_are_replaced_where_they_are() {
        let blocks = "<<<<<<< old\nb\n=======\nB\nB2\n>>>>>>> new\n\n<<<<<<<\nd\n=======\n>>>>>>>\n";
        assert_eq!(edit("a\nb\nc\nd\ne", blocks).unwrap(), "a\nB\nB2\nc\ne");
        assert_eq!(edit("a\r\nb\r\nd\r\n", blocks).unwrap(), "a\r\nB\r\nB2\r\n");
        assert_eq!(edit("a\nb", "<<<<<<<\nb\n=======\nc\n>>>>>>>").unwrap(), "a\nc", "no line end was there before");
        assert_eq!(edit("a\r\nb", "<<<<<<<\nb\n=======\nB\nB2\n>>>>>>>").unwrap(), "a\r\nB\r\nB2");
    }

    #[test]
    fn a_line_of_equal_signs_can_be_text() {
        let text = "Usage\n=======\nold\n";
        let block = "<<<<<<<\nUsage\n=======\nold\n=======\nUsage\n=======\nnew\n>>>>>>>\n";
        assert!(edit(text, block).unwrap_err().contains("more than one line ======="));
        let longer = "<<<<<<<<\nUsage\n=======\nold\n========\nUsage\n=======\nnew\n>>>>>>>>\n";
        assert_eq!(edit(text, longer).unwrap(), "Usage\n=======\nnew\n");
        assert_eq!(edit("=========\n", "<<<<<<<\n=========\n=======\nnew\n>>>>>>>").unwrap(), "new\n");
    }

    #[test]
    fn what_is_not_there_exactly_once_is_an_error() {
        let one = |old: &str| format!("<<<<<<<\n{old}\n=======\nnew\n>>>>>>>\n");
        let text = "fn a() {\n    one();\n}\nfn b() {\n    two();\n}\n";
        let error = |input: &str| edit(text, input).unwrap_err();
        assert_eq!(error(&one("three")), "the old lines are not there");
        assert!(error(&one("}")).contains("there 2 times, at line 3, 6"));
        let spaces = "at line 4, but not \"  two();\": line 5 is \"    two();\", with other spaces";
        assert!(error(&one("fn b() {\n  two();")).ends_with(spaces));
        assert!(error(&one("fn b() {\n    2();")).ends_with("but not \"    2();\": line 5 is \"    two();\""));
        assert!(error(&one("}\nfn c() {")).contains("line 4 is \"fn b() {\""));
        // The first block fits, the second does not: nothing comes of either.
        assert!(error(&(one("    one();") + &one("three"))).starts_with("block 2 of 2: "));
        for input in ["", "text", "<<<<<<<\na\n", "<<<<<<<\na\n=======\nb\n", "<<<<<<<\n=======\nb\n>>>>>>>\n"] {
            assert!(edit("a\n", input).is_err(), "{input:?}");
        }
    }

    #[test]
    fn the_file_takes_the_new_text_whole_unless_it_changed() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = std::env::temp_dir().join(format!("emptiness-edit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (file, link) = (dir.join("run.sh"), dir.join("link"));
        fs::write(&file, "old\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o750)).unwrap();
        symlink(&file, &link).unwrap();
        write(&link, "old\n", "new\n").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "new\n");
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o750);
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink(), "a link stays a link");
        let error = write(&file, "old\n", "newer\n").unwrap_err();
        assert!(error.to_string().contains("changed by something else"), "{error}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "new\n");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2, "nothing is left beside it");
        fs::remove_dir_all(&dir).unwrap();
    }
}
