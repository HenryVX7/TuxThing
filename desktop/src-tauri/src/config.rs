#[cfg(test)]
pub fn refuse_in_tests(what: &str) {
    panic!("a test reached the user's {what}; give it a scratch path or a fake instead");
}

#[cfg(not(test))]
pub fn refuse_in_tests(_: &str) {}
