use std::collections::BTreeMap;

use testsuite_internal::loader::{load_files, DraftFile};

pub(crate) type TestCaseTree = BTreeMap<String, TestCaseNode>;

pub(crate) enum TestCaseNode {
    Submodule(TestCaseTree),
    TestFile(DraftFile),
}

impl TestCaseNode {
    fn submodule_mut(&mut self) -> Result<&mut TestCaseTree, Box<dyn std::error::Error>> {
        match self {
            TestCaseNode::Submodule(tree) => Ok(tree),
            TestCaseNode::TestFile(_) => Err("Expected a sub-module, found a test file".into()),
        }
    }
}

pub(crate) fn load_suite(
    suite_path: &str,
    draft: &str,
) -> Result<TestCaseTree, Box<dyn std::error::Error>> {
    let mut root = TestCaseTree::new();
    for file in load_files(suite_path, draft)? {
        insert_into_module_tree(&mut root, file)?;
    }
    Ok(root)
}

fn insert_into_module_tree(
    tree: &mut TestCaseTree,
    file: DraftFile,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut current = tree;
    let mut segments: Vec<&str> = file.relative.split('/').collect();
    let file_name = segments
        .pop()
        .and_then(|name| name.strip_suffix(".json"))
        .expect("Invalid filename")
        .to_owned();

    for segment in segments {
        current = current
            .entry(segment.to_owned())
            .or_insert_with(|| TestCaseNode::Submodule(TestCaseTree::new()))
            .submodule_mut()?;
    }
    current.insert(file_name, TestCaseNode::TestFile(file));

    Ok(())
}
