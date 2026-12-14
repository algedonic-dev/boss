-- A person is seated at stations (design 59728673 D4, car 2; backlog
-- 274148b2): the station names, in the order the person serves them, the
-- same shape as the agents registry's `stations`. A flag a job owes a
-- person reaches the desk of the first seated person up the job's station
-- line, else every holder of the root's authority role. Nullable: NULL is
-- seated nowhere, and an employee write that does not state `stations`
-- keeps what the row holds (boss-people's upsert COALESCEs it).
ALTER TABLE employees ADD COLUMN IF NOT EXISTS stations text[];
