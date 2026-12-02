<?php
declare(strict_types=1);

namespace ReynoTECH\Approvals\Tests\Feature;

// Generates tests/oracle/schema_<driver>.json: the statements the PHP package's migrations run, which
// tests/php_database.rs replays to get a database the PHP package migrated. Run from a checkout of
// reynotech/laravel-approvals, once per driver (nothing, -c phpunit.mysql.xml, -c phpunit.pgsql.xml):
//   ORACLE_DIR=/path/to/tests/oracle vendor/bin/phpunit --bootstrap tests/bootstrap.php SchemaTest.php

use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Schema;
use ReynoTECH\Approvals\Tests\TestCase;

final class SchemaTest extends TestCase
{
    public function test_dump(): void
    {
        // The set up ran the migrations already: start from nothing and record them.
        Schema::dropAllTables();

        $connection = DB::connection();
        $connection->enableQueryLog();
        foreach (glob(getcwd() . '/database/migrations/*.php') as $file) {
            (require $file)->up();
        }

        $statements = [];
        foreach ($connection->getQueryLog() as $query) {
            if (preg_match('/^\s*(create|alter)\s/i', $query['query'])) {
                $statements[] = $query['query'];
            }
        }

        $driver = $connection->getDriverName();
        file_put_contents(
            getenv('ORACLE_DIR') . "/schema_{$driver}.json",
            json_encode($statements, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES) . "\n"
        );
        $this->assertNotEmpty($statements);
    }
}
